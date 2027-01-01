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
use snip_geometry::design::keycap::{self, Cap};

use crate::theme::{FONT_TEXT, Palette, TypeRamp as _, palette};
use crate::widgets::motion::{FAST, Transition, decelerate, transition};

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
    pub(crate) fn metrics(self) -> Cap {
        match self {
            CapSize::Small => keycap::SMALL,
            CapSize::Medium => keycap::MEDIUM,
            CapSize::Large => keycap::LARGE,
        }
    }
}

/// One cap: the fill, a 1 px edge, the lip inside its bottom; semibold text.
fn cap(label: SharedString, size: CapSize, dim_hc: bool, p: &Palette) -> gpui::Div {
    let m = size.metrics();
    let (stroke, lip, text) = if dim_hc {
        (p.text_disabled, p.text_disabled, p.text_disabled)
    } else {
        (p.cap_stroke, p.cap_lip, p.cap_text)
    };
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
            BoxShadow::new(px(0.0), px(0.0), stroke)
                .spread_radius(px(1.0))
                .inset(),
            BoxShadow::new(px(0.0), px(-m.lip), lip).inset(),
        ])
        .font_family(FONT_TEXT)
        .text_size(px(m.text))
        .line_height(px(m.text + 4.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(text)
        .whitespace_nowrap()
        .child(label)
}

const LETTERS: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];
const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
const F_KEYS: [&str; 24] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15",
    "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
];

fn static_cap_str(k: &str) -> Option<&'static str> {
    match k {
        "Win" => Some("Win"),
        "Ctrl" => Some("Ctrl"),
        "Alt" => Some("Alt"),
        "Shift" => Some("Shift"),
        "PrtScn" => Some("PrtScn"),
        _ => {
            let bytes = k.as_bytes();
            if bytes.len() == 1 {
                let b = bytes[0];
                if b.is_ascii_uppercase() {
                    return Some(LETTERS[usize::from(b - b'A')]);
                }
                if b.is_ascii_digit() {
                    return Some(DIGITS[usize::from(b - b'0')]);
                }
            } else if let Some(rest) = k.strip_prefix('F')
                && !rest.starts_with('0')
                && let Ok(n) = rest.parse::<usize>()
                && (1..=24).contains(&n)
            {
                return Some(F_KEYS[n - 1]);
            }
            None
        }
    }
}

fn key_cap_label(key: snip_settings::Key) -> SharedString {
    match key {
        snip_settings::Key::Letter(c) if c.is_ascii_uppercase() => {
            SharedString::new_static(LETTERS[usize::from(c as u8 - b'A')])
        }
        snip_settings::Key::Digit(d) if d <= 9 => SharedString::new_static(DIGITS[usize::from(d)]),
        snip_settings::Key::F(n) if (1..=24).contains(&n) => {
            SharedString::new_static(F_KEYS[usize::from(n - 1)])
        }
        snip_settings::Key::PrintScreen => SharedString::new_static("PrtScn"),
        other => SharedString::from(other.to_string()),
    }
}

/// The keys of a shortcut, one per cap, using static labels without intermediate formatting.
pub(crate) fn keys_of_shortcut(shortcut: snip_settings::Shortcut) -> Vec<SharedString> {
    let mut out = Vec::with_capacity(5);
    if shortcut.win {
        out.push(SharedString::new_static("Win"));
    }
    if shortcut.ctrl {
        out.push(SharedString::new_static("Ctrl"));
    }
    if shortcut.alt {
        out.push(SharedString::new_static("Alt"));
    }
    if shortcut.shift {
        out.push(SharedString::new_static("Shift"));
    }
    out.push(key_cap_label(shortcut.key));
    out
}

/// The keys of a shortcut's text (`Win+Shift+S`), one per cap.
pub(crate) fn keys_of(text: &str) -> Vec<SharedString> {
    text.split('+')
        .filter(|k| !k.is_empty())
        .map(|k| match static_cap_str(k) {
            Some(s) => SharedString::new_static(s),
            None => SharedString::from(k.to_owned()),
        })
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
    pub(crate) fn big(self) -> Keycaps {
        self.size(CapSize::Large)
    }

    /// Kept across frames under `id`, so that dimming fades over 167 ms rather than jumping.
    pub fn id(mut self, id: impl Into<ElementId>) -> Keycaps {
        self.id = Some(id.into());
        self
    }

    /// Faded: the keys are not snip's now (their switch is off, or snip is paused).
    pub(crate) fn dim(mut self, dim: bool) -> Keycaps {
        self.dim = dim;
        self
    }
}

impl Keycaps {
    fn build_element(self, window: &mut Window, cx: &mut App) -> impl gpui::Styled + gpui::Element {
        let p = palette(cx);
        let size = self.size;
        let dim_hc = p.high_contrast && self.dim;
        let target = if self.dim && !p.high_contrast {
            keycap::PAUSED
        } else {
            1.0
        };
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
                    .border_color(if dim_hc {
                        p.text_disabled
                    } else {
                        p.ctrl_stroke_bottom
                    })
                    .type_caption()
                    .text_color(if dim_hc {
                        p.text_disabled
                    } else {
                        p.text_secondary
                    })
                    .child("None"),
            );
        }
        row.children(self.keys.into_iter().map(|k| cap(k, size, dim_hc, &p)))
    }
}

impl RenderOnce for Keycaps {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.build_element(window, cx)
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
            .h(px(32.0))
            .min_w(px(168.0))
            .px(px(11.0))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .border_1()
            .border_color(p.ctrl_stroke)
            .bg(p.input_active)
            .shadow(vec![BoxShadow::new(px(0.0), px(-2.0), p.accent).inset()])
            .type_body()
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

#[cfg(test)]
mod tests {
    use gpui::InteractiveElement as _;

    use super::*;

    #[test]
    fn keys_of_shortcut_matches_text_parsing() {
        for text in [
            "Win+Shift+S",
            "Ctrl+Alt+F10",
            "Ctrl+Alt+Shift+0",
            "Win+Ctrl+F24",
            "PrtScn",
            "F1",
        ] {
            let s: snip_settings::Shortcut = text.parse().expect("valid shortcut");
            assert_eq!(keys_of_shortcut(s), keys_of(text), "{text}");
        }
    }

    struct ListeningHost;

    impl gpui::Render for ListeningHost {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div().p_4().child(
                div()
                    .debug_selector(|| "listen".into())
                    .child(ListeningField::new(Vec::new())),
            )
        }
    }

    #[gpui::test]
    fn listening_field_is_32_px_tall(cx: &mut gpui::TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| ListeningHost);
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let b = cx
            .debug_bounds("listen")
            .unwrap_or_else(|| panic!("listening field rendered"));
        assert!(
            (f32::from(b.size.height) - 32.0).abs() < 0.01,
            "height {} != 32",
            f32::from(b.size.height)
        );
    }

    #[gpui::test]
    fn a11y_high_contrast_dim_keycaps_avoid_alpha_dimming(cx: &mut gpui::TestAppContext) {
        use crate::theme::{Palette, Theme};
        use crate::widgets::a11y::windows_contrast_themes;

        let (_, cx) = cx.add_window_view(|_, _| ListeningHost);
        for (name, hc) in windows_contrast_themes() {
            let p = Palette::high_contrast(&hc);
            cx.update(|_, cx| {
                crate::theme::apply(
                    Theme {
                        dark: p.dark,
                        accent: hc.highlight,
                        accent_text: snip_win::AccentTextColors::fallback(p.dark),
                        high_contrast: Some(hc),
                    },
                    cx,
                );
            });
            let opacity = cx.update(|window, cx| {
                let mut el = Keycaps::new(keys_of("Win+Shift+S"))
                    .dim(true)
                    .build_element(window, cx);
                el.style().opacity.unwrap_or(1.0)
            });
            assert!(
                opacity >= 0.99,
                "{name}: High Contrast dimmed keycaps must use GrayText instead of opacity {opacity}"
            );
        }
    }
}
