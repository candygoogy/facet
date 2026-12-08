//! A 16 px delay dial: a ring with a hand at twelve for no delay, or an accent arc sweeping
//! clockwise for 3, 5 and 10 seconds. When animated (in the toolbar field), changing the
//! delay sweeps the arc smoothly over 220 ms.

use std::f32::consts::{FRAC_PI_2, TAU};
use std::time::Duration;

use crate::theme::palette;
use crate::widgets::motion::{Transition, transition};
use gpui::{
    App, ElementId, Hsla, IntoElement, ParentElement as _, PathBuilder, Pixels, Point, RenderOnce,
    Styled as _, Window, canvas, div, point, px,
};

/// How long the dial's arc takes to sweep from one delay to the next.
const SWEEP: Duration = crate::widgets::motion::NORMAL;

/// The dial's size in DIPs.
const SIZE: f32 = 16.0;

/// Maps delay seconds (0, 3, 5, 10) to the dial's fraction of a full turn.
pub fn delay_fraction(seconds: u8) -> f32 {
    match seconds {
        0 => 0.0,
        3 => 0.3,
        5 => 0.5,
        _ => 1.0,
    }
}

/// A 16 px delay dial showing `fraction` of a full turn (`0.0..=1.0`).
#[derive(IntoElement)]
pub struct DelayDial {
    id: Option<ElementId>,
    fraction: f32,
    ink: Option<Hsla>,
}

impl DelayDial {
    /// A static dial for menu rows (no transition state).
    pub fn static_dial(fraction: f32) -> DelayDial {
        DelayDial {
            id: None,
            fraction: fraction.clamp(0.0, 1.0),
            ink: None,
        }
    }

    /// An animated dial keyed by `id` (the toolbar's delay field).
    pub fn animated(id: impl Into<ElementId>, fraction: f32) -> DelayDial {
        DelayDial {
            id: Some(id.into()),
            fraction: fraction.clamp(0.0, 1.0),
            ink: None,
        }
    }

    /// Overrides the neutral ring/hand ink (defaults to the theme's text colour).
    pub fn ink(mut self, ink: Hsla) -> DelayDial {
        self.ink = Some(ink);
        self
    }
}

/// Builds a stroked polyline approximation of an arc centred at `c` with radius `r`,
/// sweeping clockwise from 12 o'clock through `sweep` radians.
fn paint_arc(
    center: Point<Pixels>,
    radius: f32,
    start_angle: f32,
    sweep: f32,
    stroke_width: f32,
    colour: Hsla,
    window: &mut Window,
) {
    let steps = ((sweep.abs() / TAU) * 36.0).ceil().clamp(6.0, 48.0) as usize;
    let mut builder = PathBuilder::stroke(px(stroke_width));
    for i in 0..=steps {
        #[allow(clippy::cast_precision_loss)]
        let t = i as f32 / steps as f32;
        let angle = start_angle + sweep * t;
        let pt = point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, colour);
    }
}

/// Paints a filled circle centred at `center` with radius `radius`.
fn paint_dot(center: Point<Pixels>, radius: f32, colour: Hsla, window: &mut Window) {
    let steps = 16usize;
    let mut builder = PathBuilder::fill();
    for i in 0..steps {
        #[allow(clippy::cast_precision_loss)]
        let angle = (i as f32 / steps as f32) * TAU;
        let pt = point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, colour);
    }
}

/// Paints a pie from 12 o'clock clockwise through `share` of a turn.
fn paint_wedge(center: Point<Pixels>, radius: f32, share: f32, colour: Hsla, window: &mut Window) {
    let sweep = share * TAU;
    let steps = ((share * 36.0).ceil() as usize).max(2);
    let mut builder = PathBuilder::fill();
    builder.move_to(center);
    for i in 0..=steps {
        #[allow(clippy::cast_precision_loss)]
        let angle = -FRAC_PI_2 + sweep * (i as f32 / steps as f32);
        builder.line_to(point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        ));
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, colour);
    }
}

impl RenderOnce for DelayDial {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let f = match self.id {
            Some(id) => transition(
                ElementId::from((id, "dial-sweep")),
                self.fraction,
                Transition::new(SWEEP).easing(crate::widgets::motion::decelerate()),
                window,
                cx,
            )
            .clamp(0.0, 1.0),
            None => self.fraction,
        };
        let ink = self.ink.unwrap_or(p.text);

        // The dial: a ring; at rest a clock's hands, armed a pie of the delay's
        // share of a turn from 12 o'clock, full as a disc inside the ring.
        div().flex_none().size(px(SIZE)).child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let center = bounds.center();
                    paint_arc(center, 6.2, -FRAC_PI_2, TAU, 1.2, ink, window);
                    if f <= 0.01 {
                        let mut hands = PathBuilder::stroke(px(1.2));
                        hands.move_to(point(center.x, center.y - px(3.4)));
                        hands.line_to(center);
                        hands.line_to(point(center.x + px(2.2), center.y + px(1.4)));
                        if let Ok(path) = hands.build() {
                            window.paint_path(path, ink);
                        }
                    } else if f >= 0.999 {
                        paint_dot(center, 4.4, ink, window);
                    } else {
                        paint_wedge(center, 6.2, f, ink.opacity(0.85), window);
                    }
                },
            )
            .size_full(),
        )
    }
}
