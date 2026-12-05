//! snip's controls: the tactile switch (a lit track
//! and a raised knob that glides across), lit push buttons, and Windows' double focus ring
//! for the keyboard.

use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, BoxShadow, ClickEvent, Div, ElementId, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled, Toggled, Window, div, linear_color_stop,
    linear_gradient, px,
};
use gpui_base::motion::Easing;
use gpui_base::{Transition, transition};

use crate::theme::{Palette, RADIUS_CONTROL, TypeRamp as _, palette};
use crate::widgets::icon::glyph;
use crate::widgets::motion::{
    FAST, NORMAL, accelerate, decelerate, faded, glide, hover_fade, hover_state, mix, set_hover,
};

/// What a click does.
type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
/// What a switch does with its new state.
type ChangeHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Windows' keyboard focus: a 2 px outer ring and a 1 px inner one, outside the control.
/// Put it last in a `relative` control whose corners are `radius`.
pub fn focus_ring(radius: f32, p: &Palette) -> Div {
    div()
        .absolute()
        .top(px(-3.0))
        .left(px(-3.0))
        .right(px(-3.0))
        .bottom(px(-3.0))
        .rounded(px(radius + 3.0))
        .border_2()
        .border_color(p.focus_outer)
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(radius + 1.0))
                .border_1()
                .border_color(p.focus_inner),
        )
}

/// The focus is on `handle` and came from the keyboard: the ring shows (as `:focus-visible`).
pub fn shows_focus(handle: &FocusHandle, window: &Window) -> bool {
    handle.is_focused(window) && window.last_input_was_keyboard()
}

/// The accent's surface, the one main action's (a [`ButtonKind::Accent`] push button, home's
/// split New): WinUI's AccentButton, as the renderer paints it. The flat accent, a faint
/// 1 px edge and a darker 1 px line along its bottom; no shadow and no glow.
pub fn accent_surface<E: Styled>(this: E, p: &Palette) -> E {
    this.bg(p.accent)
        .border_1()
        .border_color(p.on_accent_edge)
        .shadow(accent_lip(p))
}

/// The darker line along the bottom of an accent surface.
fn accent_lip(p: &Palette) -> Vec<BoxShadow> {
    vec![BoxShadow::new(px(0.0), px(-1.0), p.on_accent_bottom).inset()]
}

/// The veil an accent surface's hover fades in over its gradient, at [`ACCENT_HOVER`] when
/// fully lit (a split half's press shows it at [`ACCENT_PRESS`]).
pub fn accent_veil(p: &Palette) -> Hsla {
    if p.dark { Hsla::black() } else { Hsla::white() }
}

/// The accent veil's strength under the pointer: the accent at 90 %, WinUI's
/// `AccentFillColorSecondary`, as the renderer's.
pub const ACCENT_HOVER: f32 = 0.10;
/// The accent veil's strength while a split half is pressed: the accent at 80 %,
/// `AccentFillColorTertiary`.
pub const ACCENT_PRESS: f32 = 0.20;

/// A focus handle kept for the element `id` across frames.
pub(crate) fn keyed_focus(id: &ElementId, window: &mut Window, cx: &mut App) -> FocusHandle {
    window
        .use_keyed_state(ElementId::from((id.clone(), "focus")), cx, |_, cx| {
            cx.focus_handle()
        })
        .read(cx)
        .clone()
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// How long the knob takes to cross, grow and stretch: the motion table's 167 ms on
/// decelerate, as the tray menu's switch.
const KNOB: Duration = FAST;

/// A greyed switch's strength.
const DISABLED_OPACITY: f32 = 0.4;

/// The knob's two gradient stops `t` of the way across (0 off, 1 on): the off knob's colour
/// blends into the lit knob's as it travels, rather than switching halfway.
fn knob_fill(off: Hsla, on: [Hsla; 2], t: f32) -> [Hsla; 2] {
    [mix(off, on[0], t), mix(off, on[1], t)]
}

/// How much a control's greyed look shows: 0 live, 1 greyed, fading over 167 ms
/// (decelerate) either way.
fn greyed(id: &ElementId, disabled: bool, window: &mut Window, cx: &mut App) -> f32 {
    let d: f32 = transition(
        ElementId::from((id.clone(), "greyed")),
        if disabled { 1.0_f32 } else { 0.0 },
        Transition::new(FAST).easing(decelerate()),
        window,
        cx,
    );
    d.clamp(0.0, 1.0)
}

/// The track's size.
const TRACK_W: f32 = 40.0;
const TRACK_H: f32 = 20.0;

/// A switch: "On" or "Off" before a 40 × 20 track whose knob glides across; the track
/// lights in the accent when on. The handler gets the state asked for; the owner shows it.
#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    checked: bool,
    disabled: bool,
    label: SharedString,
    inert: bool,
    selector: Option<SharedString>,
    on_change: Option<ChangeHandler>,
}

impl Toggle {
    /// A switch named `label` for screen readers.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Toggle {
        Toggle {
            id: id.into(),
            checked: false,
            disabled: false,
            label: label.into(),
            inert: false,
            selector: None,
            on_change: None,
        }
    }

    /// On or off.
    pub fn checked(mut self, checked: bool) -> Toggle {
        self.checked = checked;
        self
    }

    /// Greyed, and deaf to clicks.
    pub fn disabled(mut self, disabled: bool) -> Toggle {
        self.disabled = disabled;
        self
    }

    /// Only shown: no focus, no clicks of its own (a menu row that holds it turns it).
    pub fn inert(mut self) -> Toggle {
        self.inert = true;
        self
    }

    /// Found by tests under `selector` (on the track, where a click toggles), its knob under
    /// `selector` and ".knob".
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> Toggle {
        self.selector = Some(selector.into());
        self
    }

    /// Called with the state asked for, by a click or by Space or Enter.
    pub fn on_change(mut self, f: impl Fn(bool, &mut Window, &mut App) + 'static) -> Toggle {
        self.on_change = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let focus = keyed_focus(&self.id, window, cx);
        let hover = hover_state(&self.id, window, cx);
        let hovered = *hover.read(cx) && !self.disabled;
        let pressed_state =
            window.use_keyed_state(ElementId::from((self.id.clone(), "pressed")), cx, |_, _| {
                false
            });
        let pressed = *pressed_state.read(cx) && !self.disabled;
        let checked = self.checked;
        let t: f32 = transition(
            ElementId::from((self.id.clone(), "knob")),
            if checked { 1.0_f32 } else { 0.0 },
            glide(KNOB),
            window,
            cx,
        );
        let grow: f32 = transition(
            ElementId::from((self.id.clone(), "grow")),
            if hovered || pressed { 1.0_f32 } else { 0.0 },
            glide(KNOB),
            window,
            cx,
        );
        let stretch: f32 = transition(
            ElementId::from((self.id.clone(), "stretch")),
            if pressed { 1.0_f32 } else { 0.0 },
            glide(KNOB),
            window,
            cx,
        );
        // WinUI tactile knob: 12 px off, 14 px on, swells under pointer, stretches wider on press.
        let knob_h = lerp(12.0, 14.0, t) + 1.5 * grow;
        let knob_w = knob_h + 3.0 * stretch;
        // Keep the stretched knob inside the track bounds (from left 9 to right 29).
        let centre = lerp(9.0 + 1.5 * stretch, 29.0 - 1.5 * stretch, t);
        let inner_h = TRACK_H - 2.0;
        let show_ring = shows_focus(&focus, window);
        let [knob_top, knob_bottom] = knob_fill(p.toggle_off, p.knob, t.clamp(0.0, 1.0));
        let knob = linear_gradient(
            180.0,
            linear_color_stop(knob_top, 0.0),
            linear_color_stop(knob_bottom, 1.0),
        );
        // Its shadow comes with the light.
        let knob_shadow = Hsla::black().opacity(0.35 * t.clamp(0.0, 1.0));
        // "On" and "Off" cross-fade (83 ms); greyed fades in and out (167 ms).
        let on_label = faded(
            &self.id,
            "on-label",
            if checked { 1.0_f32 } else { 0.0 },
            window,
            cx,
        )
        .clamp(0.0, 1.0);
        let grey = greyed(&self.id, self.disabled, window, cx);
        let label_colour = mix(p.text, p.text_disabled, grey);
        let track_on = linear_gradient(
            180.0,
            linear_color_stop(p.track_on[0], 0.0),
            linear_color_stop(p.track_on[1], 1.0),
        );
        let on_change = self.on_change.clone();
        let knob_selector = self.selector.as_ref().map(|s| format!("{s}.knob"));
        let disabled = self.disabled;
        // An inert switch only shows its state; the row around it takes the input.
        let live = !disabled && !self.inert;

        let track = div()
            .id(self.id.clone())
            .relative()
            .flex_none()
            .w(px(TRACK_W))
            .h(px(TRACK_H))
            .rounded(px(TRACK_H / 2.0))
            .border_1()
            .border_color(p.toggle_off.opacity(1.0 - t))
            .bg(p.toggle_off_fill)
            .role(Role::Switch)
            .aria_label(self.label.clone())
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .when(live, |this| {
                this.cursor_pointer()
                    .track_focus(&focus.clone().tab_stop(true))
            })
            .when(grey > 0.0, |this| {
                this.opacity(1.0 - (1.0 - DISABLED_OPACITY) * grey)
            })
            .when_some(self.selector.clone(), |this, s| {
                this.debug_selector(move || s.to_string())
            })
            .on_hover(set_hover(hover))
            .when(live, |this| {
                let p_down = pressed_state.clone();
                let p_up = pressed_state.clone();
                let p_out = pressed_state.clone();
                this.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    p_down.update(cx, |v, _| *v = true);
                    window.refresh();
                })
                .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                    p_up.update(cx, |v, _| *v = false);
                    window.refresh();
                })
                .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
                    p_out.update(cx, |v, _| *v = false);
                    window.refresh();
                })
            })
            .when_some(on_change.filter(|_| live), |this, f| {
                this.on_click(move |_, window, cx| f(!checked, window, cx))
            })
            // The lit track fades in over the outline as the knob crosses.
            .child(
                div()
                    .absolute()
                    .top(px(-1.0))
                    .left(px(-1.0))
                    .w(px(TRACK_W))
                    .h(px(TRACK_H))
                    .rounded(px(TRACK_H / 2.0))
                    .bg(track_on)
                    .shadow(vec![
                        BoxShadow::new(px(0.0), px(1.0), Hsla::black().opacity(0.18))
                            .blur_radius(px(1.0))
                            .inset(),
                    ])
                    .opacity(t),
            )
            .child(
                div()
                    .absolute()
                    .left(px(centre - knob_w / 2.0))
                    .top(px((inner_h - knob_h) / 2.0))
                    .w(px(knob_w))
                    .h(px(knob_h))
                    .rounded(px(knob_h / 2.0))
                    .bg(knob)
                    .when_some(knob_selector, |this, s| this.debug_selector(move || s))
                    .when(t > 0.0, |this| {
                        this.shadow(vec![
                            BoxShadow::new(px(0.0), px(1.0), knob_shadow).blur_radius(px(2.0)),
                        ])
                    }),
            )
            .when(show_ring, |this| this.child(focus_ring(TRACK_H / 2.0, &p)));

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.0))
            .child(
                // "Off", the wider word, holds the width; "On" lies over it, to the right.
                // Both are plain strings, which GPUI keeps out of the accessibility tree:
                // screen readers get the track's name and its toggled state only.
                div()
                    .relative()
                    .min_w(px(24.0))
                    .text_right()
                    .type_body()
                    .text_color(label_colour)
                    .child(div().opacity(1.0 - on_label).child("Off"))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .opacity(on_label)
                            .child("On"),
                    ),
            )
            .child(track)
    }
}

/// A push button's look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonKind {
    /// A raised control: a light edge on top, a firmer one below.
    #[default]
    Standard,
    /// The one main action: the accent, lit from above.
    Accent,
    /// No fill until the pointer comes (icon buttons in a row).
    Subtle,
}

/// A push button: 32 px tall, an optional glyph before the label and one after it.
#[derive(IntoElement)]
pub struct PushButton {
    id: ElementId,
    label: Option<SharedString>,
    icon: Option<&'static str>,
    trailing: Option<&'static str>,
    kind: ButtonKind,
    disabled: bool,
    accessible: Option<SharedString>,
    selector: Option<SharedString>,
    focus: Option<FocusHandle>,
    min_width: Option<f32>,
    swap: Option<Swap>,
    inert: bool,
    on_click: Option<ClickHandler>,
}

/// The glyph and text a [`PushButton`] swaps to, and whether it shows them now.
struct Swap {
    icon: &'static str,
    label: SharedString,
    on: bool,
}

/// The old glyph and text's share of a swap's 250 ms (83 ms); the new ones take the rest.
const SWAP_OUT: f32 = snip_geometry::design::motion::FASTER_MS as f32
    / snip_geometry::design::motion::NORMAL_MS as f32;

/// How much the old and the new content of a swap show, `s` of the way through it (0 to 1,
/// over 250 ms): the old fades out first (83 ms, accelerate), then the new fades in
/// (167 ms, decelerate), as the renderer's Copied check.
fn swap_alphas(s: f32) -> (f32, f32) {
    let s = s.clamp(0.0, 1.0);
    let old = 1.0 - accelerate().sample((s / SWAP_OUT).min(1.0));
    let new = decelerate().sample(((s - SWAP_OUT) / (1.0 - SWAP_OUT)).max(0.0));
    (old.clamp(0.0, 1.0), new.clamp(0.0, 1.0))
}

impl PushButton {
    /// A standard button.
    pub fn new(id: impl Into<ElementId>) -> PushButton {
        PushButton {
            id: id.into(),
            label: None,
            icon: None,
            trailing: None,
            kind: ButtonKind::Standard,
            disabled: false,
            accessible: None,
            selector: None,
            focus: None,
            min_width: None,
            swap: None,
            inert: false,
            on_click: None,
        }
    }

    /// While `on`, the glyph and text swap to `icon` and `label` (a Copy button's "Copied"):
    /// the old fade out, then the new fade in. The button keeps the width of its own glyph
    /// and text, so give the longer text to [`PushButton::label`].
    pub fn swaps_to(
        mut self,
        icon: &'static str,
        label: impl Into<SharedString>,
        on: bool,
    ) -> PushButton {
        self.swap = Some(Swap {
            icon,
            label: label.into(),
            on,
        });
        self
    }

    /// Takes the keyboard focus through `handle` (a button the window focuses as it opens)
    /// instead of a handle of its own.
    pub fn focus(mut self, handle: &FocusHandle) -> PushButton {
        self.focus = Some(handle.clone());
        self
    }

    /// At least `width` wide.
    pub fn min_width(mut self, width: f32) -> PushButton {
        self.min_width = Some(width);
        self
    }

    /// Its text.
    pub fn label(mut self, label: impl Into<SharedString>) -> PushButton {
        self.label = Some(label.into());
        self
    }

    /// A glyph before the text ([`crate::widgets::icon::glyph`]'s code points); alone, the
    /// button is square.
    pub fn icon(mut self, code: &'static str) -> PushButton {
        self.icon = Some(code);
        self
    }

    /// A small glyph after the text (an arrow out for a button that opens Windows' settings).
    pub fn trailing(mut self, code: &'static str) -> PushButton {
        self.trailing = Some(code);
        self
    }

    /// Its look.
    pub fn kind(mut self, kind: ButtonKind) -> PushButton {
        self.kind = kind;
        self
    }

    /// Greyed, and deaf to clicks.
    pub fn disabled(mut self, disabled: bool) -> PushButton {
        self.disabled = disabled;
        self
    }

    /// Only shown, as it looks: no focus, no hover, no clicks, nothing for screen readers
    /// (a button on a bar fading away under the one that replaces it).
    pub fn inert(mut self) -> PushButton {
        self.inert = true;
        self
    }

    /// The name screen readers announce, for a button without text.
    pub fn accessible_label(mut self, label: impl Into<SharedString>) -> PushButton {
        self.accessible = Some(label.into());
        self
    }

    /// Found by tests under `selector`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> PushButton {
        self.selector = Some(selector.into());
        self
    }

    /// What a click (or Space or Enter) does.
    pub fn on_click(
        mut self,
        f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> PushButton {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl PushButton {
    /// The one name screen readers get: the text shown now (the swapped one while it is
    /// on). The texts drawn are plain strings, which GPUI keeps out of the accessibility
    /// tree, so a cross-fade's fading text is never read.
    fn accessible_name(&self) -> Option<SharedString> {
        match &self.swap {
            Some(swap) if swap.on => Some(swap.label.clone()),
            _ => self.accessible.clone().or_else(|| self.label.clone()),
        }
    }
}

impl RenderOnce for PushButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let focus = match self.focus.clone() {
            Some(handle) => handle,
            None => keyed_focus(&self.id, window, cx),
        };
        let show_ring = shows_focus(&focus, window);
        let disabled = self.disabled;
        // An inert button only shows itself; it takes no input and is not announced.
        let inert = self.inert;
        let live = !disabled && !inert;
        let icon_only = self.label.is_none();
        let name = self.accessible_name();
        // A swap runs 250 ms linearly; its two halves take their own curves (swap_alphas).
        let swapped = self.swap.as_ref().map(|swap| {
            let v: f32 = transition(
                ElementId::from((self.id.clone(), "swap")),
                if swap.on { 1.0_f32 } else { 0.0 },
                Transition::new(NORMAL).easing(Easing::Linear),
                window,
                cx,
            );
            let v = v.clamp(0.0, 1.0);
            let (old, new) = swap_alphas(if swap.on { v } else { 1.0 - v });
            // The first content's and the swapped content's strengths.
            if swap.on { (old, new) } else { (new, old) }
        });
        let text = match (self.kind, disabled) {
            (_, true) => p.text_disabled,
            (ButtonKind::Accent, false) => p.on_accent,
            _ => p.text,
        };
        let radius = RADIUS_CONTROL;
        // Every kind's hover fades in and out (the accent's as a veil over its gradient, as
        // home's New and the welcome's Done); a press shows at once.
        let (hover, lit) = hover_fade(&self.id, window, cx);
        let hovered = *hover.read(cx) && !disabled;
        let lit_fill = match self.kind {
            ButtonKind::Subtle => p.subtle_hover,
            _ => p.ctrl_hover,
        };
        let rest = match self.kind {
            ButtonKind::Subtle => lit_fill.opacity(0.0),
            _ => p.ctrl,
        };
        let fill = faded(
            &self.id,
            "button-fill",
            if hovered { lit_fill } else { rest },
            window,
            cx,
        );
        let veil = accent_veil(&p);
        let veiled = self.kind == ButtonKind::Accent && !disabled && lit > 0.0;
        div()
            .id(self.id.clone())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .h(px(32.0))
            .rounded(px(radius))
            .border_1()
            .map(|this| {
                if icon_only {
                    this.w(px(32.0))
                } else {
                    this.px(px(12.0))
                }
            })
            .when_some(self.min_width, |this, w| this.min_w(px(w)))
            .type_body()
            .whitespace_nowrap()
            .text_color(text)
            .when(!inert, |this| {
                this.role(Role::Button)
                    .when_some(name, |this, n| this.aria_label(n))
            })
            .when_some(self.selector.clone(), |this, s| {
                this.debug_selector(move || s.to_string())
            })
            .map(|this| match self.kind {
                ButtonKind::Standard => this
                    .bg(fill)
                    .border_color(p.ctrl_stroke)
                    .shadow(vec![
                        BoxShadow::new(px(0.0), px(1.0), p.edge).inset(),
                        BoxShadow::new(px(0.0), px(-1.0), p.ctrl_stroke_bottom).inset(),
                    ])
                    .when(live, |this| {
                        this.active(|s| s.bg(p.ctrl_pressed).text_color(p.text_secondary))
                    }),
                ButtonKind::Accent if disabled => {
                    this.bg(p.subtle).border_color(gpui::transparent_black())
                }
                ButtonKind::Accent => {
                    // Pressed: the paler fill without its edge and bottom line, and the
                    // softer text (the renderer's pressed AccentButton).
                    accent_surface(this, &p)
                        .when(live, |this| {
                            this.active(|s| {
                                s.bg(p.accent_pressed)
                                    .border_color(gpui::transparent_black())
                                    .shadow(Vec::new())
                                    .text_color(p.on_accent_pressed)
                            })
                        })
                        .when(veiled, |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(px(radius - 1.0))
                                    .bg(veil.opacity(ACCENT_HOVER * lit)),
                            )
                        })
                }
                ButtonKind::Subtle => this
                    .bg(fill)
                    .border_color(gpui::transparent_black())
                    .when(live, |this| this.active(|s| s.bg(p.subtle_pressed))),
            })
            .when(!inert, |this| this.on_hover(set_hover(hover)))
            .when(live, |this| {
                this.cursor_pointer()
                    .track_focus(&focus.clone().tab_stop(true))
            })
            .when_some(self.on_click.filter(|_| live), |this, f| {
                this.on_click(move |e, window, cx| f(e, window, cx))
            })
            .map(|this| match (self.swap, swapped) {
                (Some(swap), Some((first, second))) => this.child(
                    // The first content holds the width; the swapped one lies over it.
                    div()
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .opacity(first)
                                .when_some(self.icon, |this, code| this.child(glyph(code, 14.0)))
                                .when_some(self.label, |this, label| this.child(label)),
                        )
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .gap(px(8.0))
                                .opacity(second)
                                .child(glyph(swap.icon, 14.0))
                                .child(swap.label),
                        ),
                ),
                _ => this
                    .when_some(self.icon, |this, code| {
                        this.child(glyph(code, if icon_only { 16.0 } else { 14.0 }))
                    })
                    .when_some(self.label, |this, label| this.child(label)),
            })
            .when_some(self.trailing, |this, code| this.child(glyph(code, 12.0)))
            .when(show_ring, |this| this.child(focus_ring(radius, &p)))
    }
}

#[cfg(test)]
mod tests {
    use gpui::Hsla;

    use super::{PushButton, SWAP_OUT, knob_fill, swap_alphas};

    #[test]
    fn the_knob_colour_blends_with_its_travel() {
        let off = Hsla::black();
        let on = [Hsla::white(), Hsla::white()];
        assert_eq!(knob_fill(off, on, 0.0), [off, off]);
        assert_eq!(knob_fill(off, on, 1.0), on);
        // A quarter of the way across, a quarter lit (no jump at halfway).
        let quarter = knob_fill(off, on, 0.25)[0].to_rgb();
        assert!((quarter.r - 0.25).abs() < 0.01, "{quarter:?}");
        let three_quarters = knob_fill(off, on, 0.75)[1].to_rgb();
        assert!((three_quarters.g - 0.75).abs() < 0.01, "{three_quarters:?}");
    }

    #[test]
    fn a_swapping_button_names_only_what_it_shows() {
        let button = |on| {
            PushButton::new("copy")
                .label("Copy version")
                .swaps_to("", "Copied", on)
                .accessible_name()
        };
        assert_eq!(button(false).as_deref(), Some("Copy version"));
        assert_eq!(button(true).as_deref(), Some("Copied"));
    }

    #[test]
    fn a_swap_fades_the_old_out_then_the_new_in() {
        assert_eq!(swap_alphas(0.0), (1.0, 0.0));
        // Halfway through the 83 ms out: the old part gone, the new not yet there.
        let (old, new) = swap_alphas(SWAP_OUT / 2.0);
        assert!(old > 0.0 && old < 1.0, "{old}");
        assert_eq!(new, 0.0);
        // Once the old is out, the new comes over the rest.
        let (old, new) = swap_alphas(SWAP_OUT + (1.0 - SWAP_OUT) / 2.0);
        assert_eq!(old, 0.0);
        assert!(new > 0.0 && new < 1.0, "{new}");
        assert_eq!(swap_alphas(1.0), (0.0, 1.0));
    }
}
