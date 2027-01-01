//! Control looks that blend instead of snapping: a small
//! tracker of each control's look and when it last changed ([`Looks`]), shared by the
//! editor's command row ([`BarLooks`]), the flyouts ([`FlyoutLooks`]), the tray menu and
//! the corner card.
//!
//! Each change blends from the look shown at that moment to the new one, on [`decelerate`],
//! over the length its pace gives for that change. Turning back halfway starts back from
//! where it got to, so passing over a control does not flash. Only painting changes:
//! hit-testing and input always use the current look. With Windows' "Animation effects"
//! off, every change is at once.

use std::time::{Duration, Instant};

use snip_geometry::design::motion as table;

use super::motion::{Blend, Dips, Motion, item_state, linear, progress, shown_state};
use super::{Bar, ControlId, ControlState, Flyout, FlyoutKind};
use crate::easing::{decelerate, decelerate_inverse, glide};

/// How long a button takes to blend into a new look, both ways: WinUI's button brush
/// transition (`ControlFasterAnimationDuration`), as the bars' buttons.
pub const BUTTON_BLEND: Duration = Duration::from_millis(table::FASTER_MS);
/// How long a menu or flyout row takes to fade out of its lit look; it lights at once
/// (the windows' menus).
pub(crate) const ROW_FADE: Duration = Duration::from_millis(table::FASTER_MS);
/// How long a colour swatch's ring takes to fade in or out.
pub(crate) const RING_FADE: Duration = Duration::from_millis(table::FASTER_MS);
/// How long a flyout switch's knob takes to slide, as the tray menu's.
pub(crate) const KNOB_SLIDE: Duration = Duration::from_millis(table::FAST_MS);
/// How long a switch's knob takes to swell under the pointer, stretch while pressed, and
/// its off and on looks to cross-fade (linear): the windows' ToggleSwitch, WinUI's
/// `ControlFasterAnimationDuration`.
pub(crate) const KNOB_MORPH: Duration = Duration::from_millis(table::FASTER_MS);

/// One switch's motion, the same in every surface as the windows' ToggleSwitch: its knob
/// travels over [`KNOB_SLIDE`] on [`decelerate`], its off and on looks cross-fade over
/// [`KNOB_MORPH`] linear, and it swells under the pointer (12 to 14 DIPs) and stretches
/// while pressed (3 DIPs wider) over [`KNOB_MORPH`] on [`decelerate`]. Each part goes on
/// from what it shows; with "Animation effects" off, each is at once.
#[derive(Debug, Clone, Copy)]
pub struct SwitchMotion {
    travel: ScalarBlend,
    fill: ScalarBlend,
    grow: ScalarBlend,
    stretch: ScalarBlend,
}

impl SwitchMotion {
    /// At rest, on or off, neither under the pointer nor pressed.
    pub const fn new(on: bool) -> SwitchMotion {
        let v = if on { 1.0 } else { 0.0 };
        SwitchMotion {
            travel: ScalarBlend::new(v, KNOB_SLIDE),
            fill: ScalarBlend::with_curve(v, KNOB_MORPH, linear),
            grow: ScalarBlend::new(0.0, KNOB_MORPH),
            stretch: ScalarBlend::new(0.0, KNOB_MORPH),
        }
    }

    /// Every part where it was going, at once: nothing left to play, even if effects come
    /// back on.
    pub fn settle(&mut self) {
        for b in [
            &mut self.travel,
            &mut self.fill,
            &mut self.grow,
            &mut self.stretch,
        ] {
            b.settle();
        }
    }

    /// The switch is `on`, under the pointer (`hovered`) and `pressed` from `now`: what
    /// changed moves there from what shows, eased when `animate`.
    pub fn set(&mut self, on: bool, hovered: bool, pressed: bool, now: Instant, animate: bool) {
        let v = if on { 1.0 } else { 0.0 };
        self.travel.set(v, now, animate);
        self.fill.set(v, now, animate);
        self.grow
            .set(if hovered || pressed { 1.0 } else { 0.0 }, now, animate);
        self.stretch
            .set(if pressed { 1.0 } else { 0.0 }, now, animate);
    }

    /// How it looks at `now`.
    pub fn look(&self, now: Instant, animate: bool) -> super::paint::SwitchLook {
        super::paint::SwitchLook {
            on: self.travel.at(now, animate),
            fill: self.fill.at(now, animate),
            hover: self.grow.at(now, animate),
            press: self.stretch.at(now, animate),
        }
    }

    /// Whether a part still moves at `now`.
    pub fn running(&self, now: Instant, animate: bool) -> bool {
        [self.travel, self.fill, self.grow, self.stretch]
            .iter()
            .any(|b| b.running(now, animate))
    }
}

/// How long a change of look from the first state to the second takes.
pub type Pace<S> = fn(S, S) -> Duration;

/// A button's pace: a press shows at once, every other change blends over
/// [`BUTTON_BLEND`] (the way back from a press too).
pub fn button_pace(_: ControlState, to: ControlState) -> Duration {
    if to == ControlState::Pressed {
        Duration::ZERO
    } else {
        BUTTON_BLEND
    }
}

/// A menu row's pace: lit at once (hovered, pressed or checked), back to a less lit look
/// over [`ROW_FADE`].
pub fn row_pace(from: ControlState, to: ControlState) -> Duration {
    let rank = |s: ControlState| match s {
        ControlState::Normal | ControlState::Disabled => 0,
        ControlState::Hovered => 1,
        ControlState::Pressed => 2,
        ControlState::Checked => 3,
    };
    if rank(to) < rank(from) {
        ROW_FADE
    } else {
        Duration::ZERO
    }
}

/// How long a segmented control's raised thumb takes to glide to the segment chosen: the
/// motion table's 250 ms on [`glide`], as the capture bar's Photo/Video pill and the
/// windows' segmented control ([`segment_glide`]).
pub(crate) const SEGMENT_GLIDE: Duration = Duration::from_millis(table::NORMAL_MS);

/// A segmented control's thumb at segment `index` (0, 1, 2…), still: each new choice glides
/// it there over [`SEGMENT_GLIDE`] on [`glide`]. One design for every row of segments on a
/// track (the GIF panel's widths, the blur flyout's looks, the shapes): one raised thumb
/// gliding, hover and press on the buttons' pace ([`button_pace`]), the labels in one
/// weight.
pub const fn segment_glide(index: f32) -> ScalarBlend {
    ScalarBlend::with_curve(index, SEGMENT_GLIDE, glide)
}

/// The raised thumb's rectangle across the segments `rects` at continuous index `pos`
/// (`0.0..=len-1`), between two segments while it glides.
pub(crate) fn segment_thumb_rect(
    mut rects: impl Iterator<Item = snip_geometry::Rect> + Clone,
    pos: f32,
) -> Option<snip_geometry::RectF> {
    use snip_geometry::RectF;
    let last = rects.clone().count().checked_sub(1)?;
    let p = pos.clamp(0.0, last as f32);
    let lo = (p.floor() as usize).min(last);
    let hi = (lo + 1).min(last);
    let frac = p - lo as f32;
    let a = RectF::from(rects.nth(lo)?);
    if lo == hi || frac <= 0.0 {
        return Some(a);
    }
    let b = RectF::from(rects.next()?);
    Some(RectF {
        left: a.left + (b.left - a.left) * frac,
        top: a.top + (b.top - a.top) * frac,
        right: a.right + (b.right - a.right) * frac,
        bottom: a.bottom + (b.bottom - a.bottom) * frac,
    })
}

/// A number eased on [`decelerate`] (or another curve) towards its target over a set time:
/// a size that grows or shrinks with a control's state (a slider thumb's accent centre, a
/// radio button's dot), a segmented control's thumb. A new target starts from the value
/// shown at that moment.
#[derive(Debug, Clone, Copy)]
pub struct ScalarBlend {
    from: f32,
    target: f32,
    since: Option<Instant>,
    duration: Duration,
    curve: fn(f32) -> f32,
}

impl ScalarBlend {
    /// At `value`, still; each change of target takes `duration`, on [`decelerate`].
    pub const fn new(value: f32, duration: Duration) -> ScalarBlend {
        ScalarBlend::with_curve(value, duration, decelerate)
    }

    /// At `value`, still; each change of target takes `duration`, on `curve`.
    pub(crate) const fn with_curve(
        value: f32,
        duration: Duration,
        curve: fn(f32) -> f32,
    ) -> ScalarBlend {
        ScalarBlend {
            from: value,
            target: value,
            since: None,
            duration,
            curve,
        }
    }

    /// Where it was going, at once: nothing left to play, even if effects come back on.
    pub fn settle(&mut self) {
        self.snap(self.target);
    }

    /// Takes `value` at once.
    pub fn snap(&mut self, value: f32) {
        self.from = value;
        self.target = value;
        self.since = None;
    }

    /// Moves towards `target` from its value at `now`, eased when `animate` (Windows'
    /// "Animation effects"), else at once. True when the target changed.
    pub fn set(&mut self, target: f32, now: Instant, animate: bool) -> bool {
        if (target - self.target).abs() <= 1e-5 {
            return false;
        }
        let shown = self.at(now, animate);
        self.from = shown;
        self.target = target;
        self.since = animate.then_some(now);
        true
    }

    /// Its value at `now`.
    pub fn at(&self, now: Instant, animate: bool) -> f32 {
        let Some(since) = self.since.filter(|_| animate) else {
            return self.target;
        };
        let elapsed = now.saturating_duration_since(since);
        if elapsed >= self.duration || self.duration.is_zero() {
            return self.target;
        }
        let k = (self.curve)(elapsed.as_secs_f32() / self.duration.as_secs_f32());
        self.from + (self.target - self.from) * k
    }

    /// Whether it still moves at `now`.
    pub fn running(&self, now: Instant, animate: bool) -> bool {
        animate
            && self
                .since
                .is_some_and(|s| now.saturating_duration_since(s) < self.duration)
    }
}

/// The radius of a slider thumb's accent centre in `state`, in DIPs: WinUI's 6 at rest,
/// 7 under the pointer, 5 while pressed.
pub fn thumb_centre_dip(state: ControlState) -> f32 {
    match state {
        ControlState::Hovered => 7.0,
        ControlState::Pressed => 5.0,
        _ => 6.0,
    }
}

/// One tracked look.
#[derive(Debug, Clone, Copy)]
struct Item<K, S> {
    key: K,
    from: S,
    to: S,
    since: Instant,
    length: Duration,
}

/// The looks of a set of controls, each keyed by `K`, in states `S` (a [`ControlState`],
/// or a switch's `bool`). Tell it each control's look before painting
/// ([`Looks::set`]); paint what [`Looks::at`] says while it blends.
#[derive(Debug, Clone)]
pub struct Looks<K, S> {
    enabled: bool,
    pace: Pace<S>,
    items: Vec<Item<K, S>>,
}

impl<K: Copy + PartialEq, S: Copy + PartialEq> Looks<K, S> {
    /// No looks yet. `enabled` is Windows' "Animation effects" setting; `pace` says how
    /// long each change takes.
    pub fn new(enabled: bool, pace: Pace<S>) -> Looks<K, S> {
        Looks {
            enabled,
            pace,
            items: Vec::new(),
        }
    }

    /// `key` looks `state` from `now`: a control seen for the first time takes it at once;
    /// one that changed blends into it.
    pub fn set(&mut self, key: K, state: S, now: Instant) {
        self.set_from(key, state, None, now, true);
    }

    pub(super) fn set_from(
        &mut self,
        key: K,
        state: S,
        initial: Option<S>,
        now: Instant,
        animate: bool,
    ) -> bool {
        let i = if let Some(i) = self.items.iter_mut().find(|i| i.key == key) {
            i
        } else {
            if initial == Some(state) {
                return false;
            }
            let initial = initial.unwrap_or(state);
            self.items.push(Item {
                key,
                from: initial,
                to: initial,
                since: now,
                length: Duration::ZERO,
            });
            let n = self.items.len();
            &mut self.items[n - 1]
        };
        if i.to == state {
            return false;
        }
        let length = if self.enabled && animate {
            (self.pace)(i.to, state)
        } else {
            Duration::ZERO
        };
        let elapsed = now.saturating_duration_since(i.since);
        // Turning back halfway: from where it got to. The curve is not symmetric, so the
        // time to start back from comes from its inverse.
        let since = if state == i.from && elapsed < i.length && !length.is_zero() {
            let reached = progress(elapsed, i.length, true, decelerate);
            let back = length.mul_f32(decelerate_inverse(1.0 - reached));
            now.checked_sub(back).unwrap_or(now)
        } else {
            now
        };
        *i = Item {
            key,
            from: i.to,
            to: state,
            since,
            length,
        };
        true
    }

    /// Windows' "Animation effects" turned `on` or off: turned off, each look is its
    /// current one at once.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            // Settled where each was going, so turning effects back on replays nothing.
            for i in &mut self.items {
                i.from = i.to;
                i.length = Duration::ZERO;
            }
        }
    }

    /// Forgets every look but those `keep` keeps.
    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.items.retain(|i| keep(&i.key));
    }

    /// Forgets every look: the next ones are taken at once.
    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// How far `i` is into its blend at `now`, while it blends.
    fn blend(&self, i: &Item<K, S>, now: Instant) -> Option<f32> {
        if i.from == i.to {
            return None;
        }
        let t = progress(
            now.saturating_duration_since(i.since),
            i.length,
            self.enabled,
            decelerate,
        );
        (t < 1.0).then_some(t)
    }

    /// The look `key` blends from at `now`, and how far the blend is (0.0 to 1.0, eased);
    /// `None` once it shows its current look.
    pub fn at(&self, key: K, now: Instant) -> Option<(S, f32)> {
        let i = self.items.iter().find(|i| i.key == key)?;
        self.blend(i, now).map(|t| (i.from, t))
    }

    /// Every look still blending at `now`: the key, the look it blends from, how far.
    pub fn blending(&self, now: Instant) -> impl Iterator<Item = (K, S, f32)> + '_ {
        self.items
            .iter()
            .filter_map(move |i| self.blend(i, now).map(|t| (i.key, i.from, t)))
    }

    pub(super) fn timed_blends(&self, now: Instant) -> impl Iterator<Item = (K, S, f32)> + '_ {
        self.items.iter().filter_map(move |i| {
            let elapsed = now.saturating_duration_since(i.since);
            (elapsed < i.length && i.from != i.to)
                .then(|| (i.key, i.from, progress(elapsed, i.length, true, decelerate)))
        })
    }

    /// Whether a look still blends at `now`: keep painting until it is false.
    pub fn running(&self, now: Instant) -> bool {
        self.items.iter().any(|i| self.blend(i, now).is_some())
    }
}

/// The ink bars under a bar's pen and highlighter buttons: a new ink blends in over
/// [`BUTTON_BLEND`], as the button's own look does.
#[derive(Debug, Clone)]
pub(crate) struct Inks {
    looks: Looks<ControlId, [u8; 4]>,
}

impl Inks {
    /// `enabled` is Windows' "Animation effects" setting.
    pub(crate) fn new(enabled: bool) -> Inks {
        Inks {
            looks: Looks::new(enabled, |_, _| BUTTON_BLEND),
        }
    }

    /// The inks shown at `now`, from each bar painted ([`Bar::ink`]).
    pub(crate) fn update(&mut self, bars: &[&[(ControlId, [u8; 4])]], now: Instant) {
        self.looks
            .retain(|id| bars.iter().any(|b| b.iter().any(|(i, _)| i == id)));
        for &(id, ink) in bars.iter().flat_map(|b| b.iter()) {
            self.looks.set(id, ink, now);
        }
    }

    pub(crate) fn set_enabled(&mut self, on: bool) {
        self.looks.set_enabled(on);
    }

    /// The ink bars still blending at `now`: each button with its old ink and how far.
    pub(crate) fn fades(&self, now: Instant) -> Vec<(ControlId, [u8; 4], f32)> {
        self.looks.blending(now).collect()
    }

    /// Whether an ink bar still blends at `now`.
    pub(crate) fn running(&self, now: Instant) -> bool {
        self.looks.running(now)
    }
}

/// The buttons of a bar painted without the bars' other animations (the editor's command
/// row, [`crate::paint_command_row`]): each blends into its hover or checked look over
/// [`BUTTON_BLEND`] and shows a press at once, as the bars' buttons do.
#[derive(Debug, Clone)]
pub struct BarLooks {
    looks: Looks<ControlId, ControlState>,
    inks: Inks,
    dips: Dips,
}

impl BarLooks {
    /// `enabled` is Windows' "Animation effects" setting.
    pub fn new(enabled: bool) -> BarLooks {
        BarLooks {
            looks: Looks::new(enabled, button_pace),
            inks: Inks::new(enabled),
            dips: Dips::new(enabled),
        }
    }

    /// Windows' "Animation effects" turned `on` or off: turned off, each button shows its
    /// current look at once.
    pub fn set_enabled(&mut self, on: bool) {
        self.looks.set_enabled(on);
        self.inks.set_enabled(on);
        self.dips.set_enabled(on);
    }

    /// `bar` as it is at `now`: what changed starts to blend.
    pub fn update(&mut self, bar: &Bar, now: Instant) {
        let shown = |id: ControlId| {
            bar.controls.iter().any(|c| c.id == id) || bar.menu.items.iter().any(|i| i.id == id)
        };
        self.looks.retain(|id| shown(*id));
        for c in &bar.controls {
            self.looks.set(c.id, shown_state(bar, c), now);
        }
        for i in &bar.menu.items {
            self.looks.set(i.id, item_state(bar, i), now);
        }
        // The chevrons follow the press itself, not an open menu's pressed look.
        self.dips
            .update(bar.controls.iter().map(|c| (c.id, c.state)), now);
        self.inks.update(&[&bar.ink], now);
    }

    /// The buttons still blending at `now`, to paint with.
    pub fn motion(&self, now: Instant) -> Motion {
        Motion {
            blends: self
                .looks
                .blending(now)
                .map(|(id, from, t)| Blend { id, from, t })
                .collect(),
            ink_fades: self.inks.fades(now),
            dips: self.dips.shown(now),
            ..Motion::SETTLED
        }
    }

    /// Whether a button or an ink bar still blends at `now`.
    pub fn running(&self, now: Instant) -> bool {
        self.looks.running(now) || self.inks.running(now) || self.dips.running(now)
    }
}

#[derive(Debug, Clone)]
struct FrameBlends {
    values: [ScalarBlend; 2],
    panel: super::FramePanel,
    bounds: snip_geometry::Rect,
    previous: Option<(super::FramePanel, Instant, snip_geometry::Rect, bool)>,
}

impl FrameBlends {
    fn fading(&self, now: Instant) -> bool {
        self.previous
            .is_some_and(|(_, start, _, _)| now.saturating_duration_since(start) < RING_FADE)
    }
}

/// The looks inside an open flyout: its rows light at once and fade out over
/// [`ROW_FADE`]; a colour swatch's ring fades in and out over [`RING_FADE`]; a switch's
/// knob slides over [`KNOB_SLIDE`]; the slider thumb's accent centre grows and shrinks
/// over [`BUTTON_BLEND`] ([`thumb_centre_dip`]); a colour field's chevron dips while it is
/// pressed ([`Dips`]). A flyout of another kind starts afresh.
#[derive(Debug, Clone)]
pub struct FlyoutLooks {
    enabled: bool,
    /// The kind of flyout the looks are of.
    kind: Option<std::mem::Discriminant<FlyoutKind>>,
    rows: Looks<ControlId, ControlState>,
    rings: Looks<ControlId, ControlState>,
    switches: Vec<(ControlId, SwitchMotion)>,
    /// The slider thumb's accent centre, in DIPs, while the flyout has a slider.
    thumb: Option<ScalarBlend>,
    /// Its segmented control's raised thumb, at the chosen segment's index, while it has one
    /// ([`segment_glide`]).
    segment: Option<ScalarBlend>,
    frame: Option<Box<FrameBlends>>,
    /// The colour fields' chevrons dipping while pressed, as the bars' drop-downs.
    dips: Dips,
}

impl FlyoutLooks {
    /// `enabled` is Windows' "Animation effects" setting.
    pub fn new(enabled: bool) -> FlyoutLooks {
        FlyoutLooks {
            enabled,
            kind: None,
            rows: Looks::new(enabled, row_pace),
            rings: Looks::new(enabled, button_pace),
            switches: Vec::new(),
            thumb: None,
            segment: None,
            frame: None,
            dips: Dips::new(enabled),
        }
    }

    /// Windows' "Animation effects" turned `on` or off: turned off, every row, ring,
    /// switch, thumb and chevron is where it goes at once.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        self.rows.set_enabled(on);
        self.rings.set_enabled(on);
        self.dips.set_enabled(on);
        if !on {
            for (_, s) in &mut self.switches {
                s.settle();
            }
            if let Some(blends) = &mut self.frame {
                blends.previous = None;
                for b in &mut blends.values {
                    b.settle();
                }
            }
            for b in [&mut self.thumb, &mut self.segment].into_iter().flatten() {
                b.settle();
            }
        }
    }

    /// The flyout open at `now`, if any: what changed in it starts to blend.
    pub fn update(&mut self, flyout: Option<&Flyout>, now: Instant) {
        let kind = flyout.map(|f| std::mem::discriminant(&f.kind));
        if kind != self.kind {
            self.kind = kind;
            // Multi-slider panels reserve rows for the thumb centres. A
            // press shrinks them at the same pace as the ordinary slider.
            self.rows.pace = if flyout
                .is_some_and(|f| matches!(f.kind, FlyoutKind::Frame(_) | FlyoutKind::Spotlight(_)))
            {
                |_, _| BUTTON_BLEND
            } else {
                row_pace
            };
            self.rows.clear();
            self.rings.clear();
            self.switches.clear();
            self.thumb = None;
            self.segment = None;
            self.frame = None;
            self.dips = Dips::new(self.enabled);
        }
        let Some(f) = flyout else { return };
        self.dips
            .update(f.controls.iter().map(|c| (c.id, c.state)), now);
        if let FlyoutKind::Frame(panel) = f.kind {
            let ratio = f32::from(panel.shape[3]);
            let on = if panel.on { 1. } else { 0. };
            let blends = self.frame.get_or_insert_with(|| {
                Box::new(FrameBlends {
                    values: [
                        segment_glide(ratio),
                        ScalarBlend::with_curve(on, RING_FADE, linear),
                    ],
                    panel,
                    bounds: f.rect,
                    previous: None,
                })
            });
            let rgb = |v: super::FramePanel| v.look == 2 && v.swatch == 5;
            if self.enabled && (blends.panel.look != panel.look || rgb(blends.panel) != rgb(panel))
            {
                // Reversing a running cross-fade swaps the two palettes. Complement
                // its progress and keep the paint order so the composite does not jump.
                let (start, reversed) = match blends.previous {
                    Some((old, start, _, reversed))
                        if blends.fading(now)
                            && old.look == panel.look
                            && rgb(old) == rgb(panel) =>
                    {
                        match now.checked_sub(
                            RING_FADE.saturating_sub(now.saturating_duration_since(start)),
                        ) {
                            Some(start) => (start, !reversed),
                            None => (now, false),
                        }
                    }
                    _ => (now, false),
                };
                blends.previous = Some((blends.panel, start, blends.bounds, reversed));
            } else if blends.panel.hue != panel.hue || !blends.fading(now) {
                // A revised source must discard its old Match swatches.
                blends.previous = None;
            }
            blends.bounds = f.rect;
            blends.panel = panel;
            blends.values[0].set(ratio, now, self.enabled);
            blends.values[1].set(on, now, self.enabled);
        }
        let slider = f.slider_id();
        let thumb = f
            .controls
            .iter()
            .find(|c| c.id == slider && f.slider.is_some())
            .map(|c| thumb_centre_dip(c.state));
        match (thumb, &mut self.thumb) {
            (Some(target), Some(blend)) => {
                blend.set(target, now, self.enabled);
            }
            (Some(target), None) => self.thumb = Some(ScalarBlend::new(target, BUTTON_BLEND)),
            (None, _) => self.thumb = None,
        }
        let chosen = f
            .controls
            .iter()
            .filter(|c| super::flyout::is_segment(c.id))
            .position(|c| c.state == ControlState::Checked)
            .map(|i| i as f32);
        match (chosen, &mut self.segment) {
            (Some(at), Some(glide)) => {
                glide.set(at, now, self.enabled);
            }
            (Some(at), None) => self.segment = Some(segment_glide(at)),
            (None, _) => self.segment = None,
        }
        let shown = |id: &ControlId| f.controls.iter().any(|c| c.id == *id);
        self.rows.retain(shown);
        self.rings.retain(shown);
        self.switches.retain(|(id, _)| shown(id));
        for c in &f.controls {
            // Swatches and segments are buttons: their own pace, not a menu row's.
            let slider = matches!(
                c.id,
                ControlId::FrameItem(super::FrameItem::Slider(_))
                    | ControlId::SpotItem(super::SpotItem::Dim | super::SpotItem::Blur)
            );
            if !slider
                && (matches!(
                    c.id,
                    ControlId::Swatch(_) | ControlId::FrameItem(_) | ControlId::SpotItem(_)
                ) || super::flyout::is_segment(c.id))
            {
                self.rings.set(c.id, c.state, now);
            } else {
                self.rows.set(c.id, c.state, now);
            }
            if let Some(on) = f.switch(c.id) {
                let hovered = matches!(c.state, ControlState::Hovered | ControlState::Pressed);
                let pressed = c.state == ControlState::Pressed;
                let i = match self.switches.iter().position(|(id, _)| *id == c.id) {
                    Some(i) => i,
                    None => {
                        self.switches.push((c.id, SwitchMotion::new(on)));
                        self.switches.len() - 1
                    }
                };
                self.switches[i]
                    .1
                    .set(on, hovered, pressed, now, self.enabled);
            }
        }
    }

    /// Adds the flyout's blends at `now` to `motion` ([`Motion::flyout_blends`],
    /// [`Motion::knobs`]).
    pub fn add_to(&self, motion: &mut Motion, now: Instant) {
        motion.flyout_blends = self
            .rows
            .blending(now)
            .chain(self.rings.blending(now))
            .map(|(id, from, t)| Blend { id, from, t })
            .collect();
        motion.knobs = self
            .switches
            .iter()
            .filter(|(_, s)| s.running(now, self.enabled))
            .map(|(id, s)| (*id, s.look(now, self.enabled)))
            .collect();
        motion.flyout_thumb = self
            .thumb
            .filter(|b| b.running(now, self.enabled))
            .map(|b| b.at(now, self.enabled));
        if let Some(blends) = &self.frame {
            motion.frame_ratio = Some(blends.values[0].at(now, self.enabled));
            motion.frame_enabled = Some(blends.values[1].at(now, self.enabled));
            if let Some((old, start, bounds, reversed)) =
                blends.previous.filter(|_| blends.fading(now))
            {
                let t =
                    now.saturating_duration_since(start).as_secs_f32() / RING_FADE.as_secs_f32();
                motion.frame_previous = Some(Box::new((old, t, bounds, reversed)));
            }
        }
        motion.flyout_segment = self
            .segment
            .filter(|b| b.running(now, self.enabled))
            .map(|b| b.at(now, self.enabled));
        motion.dips.extend(self.dips.shown(now));
    }

    /// Repaint the full height vacated by a closing set of RGB sliders.
    pub fn paint_bounds(&self, f: &Flyout) -> snip_geometry::Rect {
        self.frame
            .as_ref()
            .and_then(|b| b.previous)
            .map_or(f.rect, |(_, _, rect, _)| f.rect.union(&rect))
    }

    /// Whether anything in the flyout still blends at `now`.
    pub fn running(&self, now: Instant) -> bool {
        self.rows.running(now)
            || self.rings.running(now)
            || self
                .switches
                .iter()
                .any(|(_, s)| s.running(now, self.enabled))
            || self.thumb.is_some_and(|b| b.running(now, self.enabled))
            || self.segment.is_some_and(|b| b.running(now, self.enabled))
            || self.frame.as_ref().is_some_and(|v| {
                v.fading(now) || v.values.iter().any(|b| b.running(now, self.enabled))
            })
            || self.dips.running(now)
    }
}

#[cfg(test)]
mod tests {
    use snip_geometry::{Mode, Monitor, MonitorId, Rect};

    use super::*;
    use snip_draw::Style;

    const N: ControlState = ControlState::Normal;
    const H: ControlState = ControlState::Hovered;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_segment_thumb_glides_between_segments_on_the_glide_curve() {
        let r = |left, right| Rect {
            left,
            top: 10,
            right,
            bottom: 38,
        };
        let segs = [r(0, 100), r(102, 202), r(204, 304)];
        assert_eq!(
            segment_thumb_rect(segs.into_iter(), 2.0),
            Some(segs[2].into())
        );
        let mid = segment_thumb_rect(segs.into_iter(), 0.5).unwrap();
        assert_eq!((mid.left, mid.right), (51.0, 151.0));
        assert_eq!(segment_thumb_rect(std::iter::empty(), 0.0), None);
        // The glide: under way at once, there after 250 ms, a new choice from where it is.
        let t0 = Instant::now();
        let mut g = segment_glide(0.0);
        assert!(g.set(2.0, t0, true));
        let early = g.at(t0 + ms(40), true);
        assert!(early > 0.0 && early < 1.0, "{early}");
        assert!(g.running(t0 + ms(249), true));
        assert_eq!(g.at(t0 + SEGMENT_GLIDE, true), 2.0);
        assert!(!g.running(t0 + SEGMENT_GLIDE, true));
        // Without "Animation effects": there at once.
        let mut still = segment_glide(0.0);
        still.set(1.0, t0, false);
        assert_eq!(still.at(t0, false), 1.0);
    }

    #[test]
    fn a_blend_halfway_differs_from_both_ends() {
        let t0 = Instant::now();
        let mut l: Looks<u8, ControlState> = Looks::new(true, button_pace);
        l.set(1, N, t0);
        assert_eq!(l.at(1, t0), None, "the first look is taken at once");
        l.set(1, H, t0);
        let (from, t) = l.at(1, t0 + ms(20)).unwrap();
        assert_eq!(from, N);
        assert!(t > 0.05 && t < 0.95, "{t}");
        assert_eq!(l.at(1, t0 + BUTTON_BLEND), None);
        assert!(!l.running(t0 + BUTTON_BLEND));
    }

    #[test]
    fn turning_back_does_not_jump() {
        let t0 = Instant::now();
        let mut l: Looks<u8, ControlState> = Looks::new(true, button_pace);
        l.set(1, N, t0);
        l.set(1, H, t0);
        let at = t0 + ms(15);
        let (_, reached) = l.at(1, at).unwrap();
        l.set(1, N, at);
        let (from, back) = l.at(1, at).unwrap();
        assert_eq!(from, H);
        // As far from Normal as it was: the blend back starts where it got to.
        assert!((back - (1.0 - reached)).abs() < 0.02, "{reached} {back}");
    }

    #[test]
    fn a_row_lights_at_once_and_fades_out() {
        let t0 = Instant::now();
        let mut l: Looks<u8, ControlState> = Looks::new(true, row_pace);
        l.set(1, N, t0);
        l.set(1, H, t0);
        assert_eq!(l.at(1, t0), None, "lit at once");
        l.set(1, N, t0 + ms(100));
        let (from, t) = l.at(1, t0 + ms(120)).unwrap();
        assert_eq!(from, H);
        assert!(t > 0.0 && t < 1.0, "{t}");
        assert_eq!(l.at(1, t0 + ms(100) + ROW_FADE), None);
        // Back over it while it fades: lit again at once.
        l.set(1, H, t0 + ms(130));
        assert_eq!(l.at(1, t0 + ms(130)), None);
    }

    fn redact(emails: bool) -> Flyout {
        let r = |right, bottom| Rect {
            left: 0,
            top: 0,
            right,
            bottom,
        };
        let kind = FlyoutKind::Redact {
            emails,
            phones: false,
        };
        super::super::flyout(kind, r(40, 40), r(800, 600), 100, &Style::default())
    }

    /// A rendered switch answers as the windows' ToggleSwitch, frame by frame at 60 and
    /// 240 Hz: travel over 167 ms on (0, 0, 0, 1), its looks cross-fading linear over
    /// 83 ms, swelling and stretching over 83 ms on (0, 0, 0, 1); turned back half-way,
    /// each part goes on from what shows; with "Animation effects" off, at once.
    #[test]
    fn a_switch_answers_as_the_windows_toggle_switch() {
        let t0 = Instant::now();
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            let mut s = SwitchMotion::new(false);
            s.set(true, true, true, t0, true);
            for n in 0..=(hz as u32 / 5) {
                let e = frame * n;
                let k = |d: Duration| (e.as_secs_f32() / d.as_secs_f32()).min(1.0);
                let l = s.look(t0 + e, true);
                assert!(
                    (l.on - decelerate(k(KNOB_SLIDE))).abs() < 1e-4,
                    "{hz} {n} {l:?}"
                );
                assert!((l.fill - k(KNOB_MORPH)).abs() < 1e-4, "{hz} {n} {l:?}");
                assert!((l.hover - decelerate(k(KNOB_MORPH))).abs() < 1e-4, "{l:?}");
                assert!((l.press - decelerate(k(KNOB_MORPH))).abs() < 1e-4, "{l:?}");
            }
            assert!(!s.running(t0 + KNOB_SLIDE, true));
            let turn = t0 + Duration::from_secs(1) + frame * 3;
            let mut s = SwitchMotion::new(false);
            s.set(true, false, false, turn - frame * 3, true);
            let before = s.look(turn, true);
            s.set(false, false, false, turn, true);
            assert_eq!(
                s.look(turn, true),
                before,
                "{hz} Hz: turned back, from what shows"
            );
            let mut off = SwitchMotion::new(false);
            off.set(true, true, false, t0, false);
            let l = off.look(t0, false);
            assert_eq!((l.on, l.fill, l.hover, l.press), (1.0, 1.0, 1.0, 0.0));
            assert!(!off.running(t0, false));
        }
    }

    /// The rendered knob has the windows' ToggleSwitch sizes, off and on alike: 12 x 12 at
    /// rest, 14 x 14 under the pointer, 17 x 14 pressed (in DIPs at 100 %).
    #[test]
    fn a_rendered_knob_has_the_toggle_switch_s_sizes() {
        use super::super::paint::{SwitchLook, switch_knob};
        let track = snip_geometry::RectF {
            left: 0.0,
            top: 0.0,
            right: 40.0,
            bottom: 20.0,
        };
        for on in [false, true] {
            for (hovered, pressed, size) in [
                (false, false, (12.0, 12.0)),
                (true, false, (14.0, 14.0)),
                (true, true, (17.0, 14.0)),
            ] {
                let k = switch_knob(track, SwitchLook::rest(on, hovered, pressed), 100);
                assert_eq!((k.right - k.left, k.bottom - k.top), size, "{on} {hovered}");
            }
        }
    }

    #[test]
    fn a_switch_s_knob_slides_and_its_flyout_stays_the_same() {
        let t0 = Instant::now();
        let mut f = FlyoutLooks::new(true);
        f.update(Some(&redact(false)), t0);
        f.update(Some(&redact(true)), t0);
        let mut m = Motion::SETTLED;
        f.add_to(&mut m, t0 + ms(40));
        let knob = m.knobs.iter().find(|k| k.0 == ControlId::RedactEmails);
        assert!(
            knob.is_some_and(|k| k.1.on > 0.3 && k.1.on < 1.0),
            "{knob:?}"
        );
        f.add_to(&mut m, t0 + KNOB_SLIDE);
        assert!(m.knobs.is_empty());
    }

    /// A colour field's chevron in the Shapes flyout dips while pressed, as the bars'
    /// drop-downs do, and is back up once the release has run its course.
    #[test]
    fn a_pressed_colour_field_s_chevron_dips() {
        let r = |right, bottom| Rect {
            left: 0,
            top: 0,
            right,
            bottom,
        };
        let kind = FlyoutKind::Shapes(snip_draw::ShapeKind::Rectangle);
        let mut open = super::super::flyout(kind, r(40, 40), r(800, 600), 100, &Style::default());
        let t0 = Instant::now();
        let mut f = FlyoutLooks::new(true);
        f.update(Some(&open), t0);
        let field = |open: &mut Flyout, state| {
            let c = open.controls.iter_mut();
            c.filter(|c| c.id == ControlId::FillColor)
                .for_each(|c| c.state = state);
        };
        field(&mut open, ControlState::Pressed);
        f.update(Some(&open), t0);
        let mut m = Motion::SETTLED;
        f.add_to(&mut m, t0 + ms(20));
        let dip = m.dip(ControlId::FillColor, true);
        assert!(dip > 0.0 && dip < 1.0, "{dip}");
        field(&mut open, N);
        f.update(Some(&open), t0 + ms(200));
        assert!(f.running(t0 + ms(250)));
        assert!(!f.running(t0 + ms(400)));
    }

    #[test]
    fn a_new_ink_blends_into_the_ink_bar() {
        let t0 = Instant::now();
        let mut b = BarLooks::new(true);
        let mut bar = capture();
        let (red, blue) = ([0, 0, 0xff, 0xff], [0xff, 0, 0, 0xff]);
        let id = bar.controls[0].id;
        bar.ink = vec![(id, red)];
        b.update(&bar, t0);
        assert!(
            b.motion(t0).ink_fades.is_empty(),
            "the first ink is taken at once"
        );
        bar.ink = vec![(id, blue)];
        b.update(&bar, t0);
        let fade = b.motion(t0 + ms(30)).ink_fade(id);
        assert!(
            fade.is_some_and(|(old, t)| old == red && t > 0.0 && t < 1.0),
            "{fade:?}"
        );
        assert!(!b.running(t0 + BUTTON_BLEND));
    }

    fn pen() -> Flyout {
        let r = |right, bottom| Rect {
            left: 0,
            top: 0,
            right,
            bottom,
        };
        super::super::flyout(
            FlyoutKind::Pen,
            r(40, 40),
            r(800, 600),
            100,
            &Style::default(),
        )
    }

    #[test]
    fn the_slider_thumb_s_centre_grows_under_the_pointer_and_shrinks_while_pressed() {
        let t0 = Instant::now();
        let mut f = FlyoutLooks::new(true);
        let mut open = pen();
        let id = open.slider_id();
        let set = |open: &mut Flyout, state| {
            open.controls.iter_mut().find(|c| c.id == id).unwrap().state = state;
        };
        f.update(Some(&open), t0);
        set(&mut open, H);
        f.update(Some(&open), t0);
        let mut m = Motion::SETTLED;
        f.add_to(&mut m, t0 + ms(20));
        assert!(m.flyout_thumb.is_some_and(|r| r > 6.0 && r < 7.0), "{m:?}");
        set(&mut open, ControlState::Pressed);
        f.update(Some(&open), t0 + ms(20));
        f.add_to(&mut m, t0 + ms(40));
        assert!(m.flyout_thumb.is_some_and(|r| r > 5.0 && r < 7.0), "{m:?}");
        f.add_to(&mut m, t0 + ms(20) + BUTTON_BLEND);
        assert_eq!(m.flyout_thumb, None, "settled at 5, its state's");
        let mut off = FlyoutLooks::new(false);
        off.update(Some(&open), t0);
        set(&mut open, H);
        off.update(Some(&open), t0);
        assert!(!off.running(t0));
    }

    #[test]
    fn nothing_runs_with_animations_off() {
        let t0 = Instant::now();
        let mut b = BarLooks::new(false);
        let mut bar = crate::command_row(&capture(), 800);
        b.update(&bar, t0);
        bar.controls[0].state = H;
        b.update(&bar, t0);
        assert!(!b.running(t0));
        assert_eq!(b.motion(t0), Motion::SETTLED);
        let mut f = FlyoutLooks::new(false);
        let mut open = redact(false);
        f.update(Some(&open), t0);
        open.toggle(ControlId::RedactEmails);
        open.controls[0].state = H;
        f.update(Some(&open), t0);
        open.controls[0].state = N;
        f.update(Some(&open), t0);
        assert!(!f.running(t0));
        let mut m = Motion::SETTLED;
        f.add_to(&mut m, t0);
        assert_eq!(m, Motion::SETTLED);
    }

    fn capture() -> Bar {
        let m = Monitor {
            id: MonitorId(1),
            bounds: Rect {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
            scale_percent: 100,
            hdr: false,
        };
        super::super::capture_bar(&m, Mode::Rectangle, false, false, false, false)
    }
}
