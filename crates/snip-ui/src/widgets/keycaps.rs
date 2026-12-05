//! Keycaps for a shortcut, in every window
//! and menu: flat keys with a lip, clearly not buttons (no drop shadow, no gradient), in three
//! sizes from [`snip_geometry::design::keycap`] (the tray's renderer draws the same ones): small
//! in menus, medium in rows and on Home, large on a summary card; `Win` `Shift` `S`, never a
//! `+` between them. A dashed empty cap stands for no key; and the listening field the caps
//! turn into while a new shortcut is pressed (the accent, a pulsing dot, the keys held so far).

use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Animation, AnimationExt as _, App, BoxShadow, ElementId, FontWeight, IntoElement,
    ParentElement as _, RenderOnce, SharedString, Styled as _, Window, div, px,
};
use gpui_base::{Transition, transition};
use snip_geometry::design::keycap::{self, Cap};

use crate::theme::{FONT_TEXT, Palette, TypeRamp as _, palette};
use crate::widgets::motion::{FAST, decelerate};

/// How long the listening dot takes to breathe out and in: the table's pulse, as the record
/// bar's dot, the app's one kind of pulse (with animations off it holds full).
const PULSE: Duration = Duration::from_millis(snip_geometry::design::motion::PULSE_MS);
/// The dot's faintest, as the record bar's dot.
const PULSE_LOW: f32 = snip_geometry::design::motion::PULSE_LOW;

/// A keycap's size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CapSize {
    /// 22 high, 11 px: in menus.
    Small,
    /// 26 high, 12 px: in rows and on Home.
    #[default]
    Medium,
    /// 40 high, 15 px: on a summary card.
    Large,
}

impl CapSize {
    /// Its numbers.
    pub fn metrics(self) -> Cap {
        match self {
            CapSize::Small => keycap::SMALL,
            CapSize::Medium => keycap::MEDIUM,
            CapSize::Large => keycap::LARGE,
        }
    }
}

/// One cap: the fill, a 1 px edge, the lip inside its bottom; semibold text.
fn cap(label: SharedString, size: CapSize, p: &Palette) -> gpui::Div {
    let m = size.metrics();
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(m.height))
        .min_w(px(m.min_width))
        .px(px(m.pad))
        .pb(px(m.lip / 2.0))
        .rounded(px(m.radius))
        .bg(p.cap)
        .shadow(vec![
            BoxShadow::new(px(0.0), px(0.0), p.cap_stroke)
                .spread_radius(px(1.0))
                .inset(),
            BoxShadow::new(px(0.0), px(-m.lip), p.cap_lip).inset(),
        ])
        .font_family(FONT_TEXT)
        .text_size(px(m.text))
        .line_height(px(m.text + 4.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.cap_text)
        .whitespace_nowrap()
        .child(label)
}

/// The keys of a shortcut's text (`Win+Shift+S`), one per cap.
pub fn keys_of(text: &str) -> Vec<SharedString> {
    text.split('+')
        .filter(|k| !k.is_empty())
        .map(|k| SharedString::from(k.to_owned()))
        .collect()
}

/// A shortcut as keycaps; no keys draws the dashed empty cap ("None").
#[derive(IntoElement)]
pub struct Keycaps {
    keys: Vec<SharedString>,
    size: CapSize,
    dim: bool,
    id: Option<ElementId>,
}

impl Keycaps {
    /// The caps of `keys`, in order, at the medium size.
    pub fn new(keys: Vec<SharedString>) -> Keycaps {
        Keycaps {
            keys,
            size: CapSize::Medium,
            dim: false,
            id: None,
        }
    }

    /// Their size.
    pub fn size(mut self, size: CapSize) -> Keycaps {
        self.size = size;
        self
    }

    /// The large caps of a summary card.
    pub fn big(self) -> Keycaps {
        self.size(CapSize::Large)
    }

    /// Kept across frames under `id`, so that dimming fades over 167 ms rather than jumping.
    pub fn id(mut self, id: impl Into<ElementId>) -> Keycaps {
        self.id = Some(id.into());
        self
    }

    /// Faded: the keys are not snip's now (their switch is off, or snip is paused).
    pub fn dim(mut self, dim: bool) -> Keycaps {
        self.dim = dim;
        self
    }
}

impl RenderOnce for Keycaps {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let size = self.size;
        let target = if self.dim { keycap::PAUSED } else { 1.0 };
        // With an id the caps fade to their strength (over 167 ms);
        // without one they show it at once.
        let strength = match self.id {
            Some(id) => transition(
                ElementId::from((id, "dim")),
                target,
                Transition::new(FAST).easing(decelerate()),
                window,
                cx,
            ),
            None => target,
        };
        let row = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(keycap::GAP))
            .when(strength < 1.0, |this| this.opacity(strength));
        if self.keys.is_empty() {
            let m = size.metrics();
            // An empty cap, with a dashed edge.
            return row.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(m.height))
                    .min_w(px(54.0))
                    .px(px(m.pad))
                    .rounded(px(m.radius))
                    .border_1()
                    .border_dashed()
                    .border_color(p.ctrl_stroke_bottom)
                    .type_caption()
                    .text_color(p.text_secondary)
                    .child("None"),
            );
        }
        row.children(self.keys.into_iter().map(|k| cap(k, size, &p)))
    }
}

/// The field a shortcut's caps turn into while it listens: the accent's edge and wash, a
/// pulsing dot, and "Press a shortcut…" or the keys held so far.
#[derive(IntoElement)]
pub struct ListeningField {
    held: Vec<SharedString>,
}

impl ListeningField {
    /// Listening, with `held` (modifier keys) down so far.
    pub fn new(held: Vec<SharedString>) -> ListeningField {
        ListeningField { held }
    }
}

impl RenderOnce for ListeningField {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let dot = div()
            .flex_none()
            .size(px(6.0))
            .rounded(px(3.0))
            .bg(p.accent)
            .with_animation(
                "listening-dot",
                Animation::new(PULSE).repeat(),
                |this, t| {
                    // Full, down to the faintest and back, easing in and out.
                    let wave = 0.5 + 0.5 * (t * std::f32::consts::TAU).cos();
                    this.opacity(PULSE_LOW + (1.0 - PULSE_LOW) * wave)
                },
            );
        let held = self.held;
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .h(px(28.0))
            .min_w(px(168.0))
            .px(px(10.0))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .border_1()
            .border_color(p.accent)
            .bg(p.accent_soft)
            .shadow(vec![
                BoxShadow::new(px(0.0), px(0.0), p.accent_soft).spread_radius(px(3.0)),
            ])
            .type_caption()
            .text_color(p.text_secondary)
            .child(dot)
            .map(|this| {
                if held.is_empty() {
                    this.child("Press a shortcut\u{2026}")
                } else {
                    let n = held.len();
                    this.children(held.into_iter().enumerate().map(move |(i, k)| {
                        div()
                            .text_color(p.text)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if i + 1 < n {
                                SharedString::from(format!("{k} +"))
                            } else {
                                SharedString::from(format!("{k} + \u{2026}"))
                            })
                    }))
                }
            })
    }
}
