//! Motion shared by every window's controls, light and quick (speed first): a fill that
//! follows the pointer with one short fade ([`HOVER_FADE`], the same for cards, buttons, the
//! navigation, menus' buttons and the segmented control), and a control that comes and goes
//! in a row of controls by unfolding from its middle ([`InlineReveal`], over [`REVEAL`]), or in
//! a column by unfolding downwards to its measured height ([`Fold`], over [`FOLD_OPEN`]). What moves
//! rides the renderer's curves: a [`glide`] on decelerate over the table's durations, which a
//! new target mid-way continues from where the value got to. Each eases only while its target
//! changes, so nothing runs at rest, and the first frame of an element adopts its state
//! without motion (no animation on a window's cold open). A press stays instant, so a click
//! answers at once. Windows' "Animation effects" off settles everything at once: gpui-base's
//! transitions and GPUI's own `with_animation` read
//! `App::reduce_motion`, which gpui-base fills from `SPI_GETCLIENTAREAANIMATION` (the app
//! reads it again whenever a window is activated); the few loops of snip's own (the scene's
//! march) ask [`App::reduce_motion`] themselves.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Bounds, ElementId, Entity, Hsla, IntoElement, ParentElement as _, Pixels,
    RenderOnce, Rgba, Styled as _, Window, div, px,
};
use gpui_base::motion::Easing;
use gpui_base::{Interpolate, Transition, transition};
use snip_geometry::design::motion as table;

/// How long a hover takes to come and go: Fluent's "faster" duration (the renderer's 83 ms).
pub const HOVER_FADE: Duration = Duration::from_millis(table::FASTER_MS);
/// Fluent's "fast" (167 ms): a command menu opening, any menu closing, a switch's knob,
/// keycaps dimming, a block folding in or out, a line of text fading in.
pub const FAST: Duration = Duration::from_millis(table::FAST_MS);
/// A list revealed from its chosen row (204 ms), as the overlay's mode menu.
pub const LIST: Duration = Duration::from_millis(table::LIST_MS);
/// Fluent's "normal" (250 ms): something that moves or changes size.
pub const NORMAL: Duration = Duration::from_millis(table::NORMAL_MS);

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

/// How a value moves to a new target over `span`, as the renderer moves things: on
/// [`decelerate`], so it is well under way in the first frames and lands exactly at the end.
/// A new target while it moves continues from where the value got to.
pub fn glide(span: Duration) -> Transition {
    Transition::new(span).easing(decelerate())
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
    Easing::CubicBezier {
        x1: 0.0,
        y1: 0.48,
        x2: 0.0,
        y2: 0.86,
    }
}

/// [`decelerate`] as a plain function, for GPUI's own `Animation`.
pub fn decelerate_at(t: f32) -> f32 {
    decelerate().sample(t)
}

/// A value that settles to a new place in the page over `span` on [`open`] (a thumb, a
/// segment's width): under way at once, with a soft landing.
pub fn settle(span: Duration) -> Transition {
    Transition::new(span).easing(open())
}

/// [`open`] as a plain function, for GPUI's own `Animation`.
pub fn open_at(t: f32) -> f32 {
    open().sample(t)
}

/// [`move_curve`] as a plain function, for GPUI's own `Animation`.
pub fn move_at(t: f32) -> f32 {
    move_curve().sample(t)
}

/// [`accelerate`] as a plain function, for GPUI's own `Animation`.
pub fn accelerate_at(t: f32) -> f32 {
    accelerate().sample(t)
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
            gap: 10.0,
            child: child.into_any_element(),
        }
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
            glide(REVEAL),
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
pub fn kept<T: Clone + 'static>(
    id: &ElementId,
    now: Option<T>,
    window: &mut Window,
    cx: &mut App,
) -> Option<T> {
    let last = window.use_keyed_state(ElementId::from((id.clone(), "kept")), cx, |_, _| None::<T>);
    match now {
        Some(value) => {
            last.update(cx, |last, _| *last = Some(value.clone()));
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

    fn bezier_points(easing: Easing) -> Option<[f32; 4]> {
        match easing {
            Easing::CubicBezier { x1, y1, x2, y2 } => Some([x1, y1, x2, y2]),
            _ => None,
        }
    }

    #[test]
    fn ui_motion_reads_shared_design_table() {
        assert_eq!(FOLD_CLOSE, Duration::from_millis(table::FOLD_CLOSE_MS));
        assert_eq!(bezier_points(open()), Some(table::OPEN));
        assert_eq!(bezier_points(move_curve()), Some(table::MOVE));
        assert_eq!(open_at(0.0), 0.0);
        assert_eq!(open_at(1.0), 1.0);
        assert_eq!(move_at(0.0), 0.0);
        assert_eq!(move_at(1.0), 1.0);
        assert!((move_at(0.5) - 0.5).abs() < 1e-3, "{}", move_at(0.5));
    }
}
