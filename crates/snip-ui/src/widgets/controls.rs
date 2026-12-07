//! snip's controls: the tactile switch (a lit track
//! and a raised knob that glides across), lit push buttons, and Windows' double focus ring
//! for the keyboard.

use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, BoxShadow, ClickEvent, Div, ElementId, FocusHandle, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled, Toggled, Window, div, px,
};
use gpui_base::motion::Easing;
use gpui_base::{Transition, transition};

use crate::theme::{Palette, RADIUS_CONTROL, TypeRamp as _, palette};
use crate::widgets::DebugSelector;
use crate::widgets::icon::glyph;
use crate::widgets::motion::{
    FAST, HOVER_FADE, NORMAL, accelerate, decelerate, faded, hover_fade, hover_state, mix,
    set_hover,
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

/// One-edge compensated elevation overlay (`ControlElevationBorderBrush` on standard controls:
/// top edge in dark mode, bottom edge in light mode) stacked over `border_1(p.ctrl_stroke)` so
/// the combined 1 px edge equals `ControlStrokeColorSecondary` without doubling border thickness.
pub(crate) fn elevation_overlay(radius: f32, p: &Palette) -> Div {
    let base = div()
        .absolute()
        .top(px(-1.0))
        .left(px(-1.0))
        .right(px(-1.0))
        .bottom(px(-1.0))
        .rounded(px(radius))
        .border_color(p.ctrl_elevation_overlay);
    if p.dark {
        base.border_t_1()
    } else {
        base.border_b_1()
    }
}

/// Bottom-edge overlay for `AccentControlElevationBorderBrush` (`ControlStrokeColorOnAccentSecondary`
/// along the bottom 1 px in both dark and light modes).
pub(crate) fn accent_elevation_overlay(radius: f32, p: &Palette) -> Div {
    div()
        .absolute()
        .top(px(-1.0))
        .left(px(-1.0))
        .right(px(-1.0))
        .bottom(px(-1.0))
        .rounded(px(radius))
        .border_b_1()
        .border_color(p.on_accent_elevation_overlay)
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

/// How long the knob takes to cross the track: 167 ms on `ControlFastOutSlowIn` `(0,0,0,1)`.
const KNOB: Duration = FAST;
/// How long the knob swells/stretches and the track/knob opacity cross-fade runs: 83 ms
/// (`ControlFasterAnimationDuration`).
const KNOB_MORPH: Duration = HOVER_FADE;

/// The tactile knob's `(width, height, centre_x)` inside the 40 × 20 track's outer coordinate
/// system for travel `t` (0 off, 1 on), hover swell `grow` (0..1) and press stretch `stretch`
/// (0..1).
///
/// Exact WinUI 3 `ToggleSwitch_themeresources.xaml` geometry:
/// - Rest: `12 × 12` in BOTH Off and On states
/// - PointerOver: `14 × 14`
/// - Pressed: `17 × 14`
/// - Centres at `x = 9.5` (Off) and `x = 29.5` (On) in outer track coordinates (`8.5` / `28.5`
///   inside the 1 px border), shifting inward by `1.5 * stretch` when stretched to stay well
///   inside the pill ends.
fn knob_geometry(t: f32, grow: f32, stretch: f32) -> (f32, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    let grow = grow.clamp(0.0, 1.0);
    let stretch = stretch.clamp(0.0, 1.0);
    let height = lerp(12.0, 14.0, grow);
    let width = height + 3.0 * stretch;
    let centre_x = lerp(9.5 + 1.5 * stretch, 29.5 - 1.5 * stretch, t);
    (width, height, centre_x)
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
    selector: Option<DebugSelector>,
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
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }

    /// Setting test selector (`setting-<key>`), formatted lazily inside `debug_selector`.
    pub(crate) fn setting_selector(mut self, key: &'static str) -> Toggle {
        self.selector = Some(DebugSelector::setting(key));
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
        let checked = self.checked;
        let disabled = self.disabled;
        // An inert switch only shows its state; the row around it takes the input.
        let live = !disabled && !self.inert;
        let t: f32 = transition(
            ElementId::from((self.id.clone(), "knob")),
            if checked { 1.0_f32 } else { 0.0 },
            Transition::new(KNOB).easing(decelerate()),
            window,
            cx,
        )
        .clamp(0.0, 1.0);
        // WinUI 3 swaps Off/On outline, accent track fill and knob visuals by opacity over
        // 83 ms linear (`ControlFasterAnimationDuration`).
        let on_fade: f32 = transition(
            ElementId::from((self.id.clone(), "on-fade")),
            if checked { 1.0_f32 } else { 0.0 },
            Transition::new(KNOB_MORPH).easing(Easing::Linear),
            window,
            cx,
        )
        .clamp(0.0, 1.0);
        let (focus, hover, pressed_state, hovered, pressed, grow, stretch, show_ring) =
            if self.inert {
                (None, None, None, false, false, 0.0_f32, 0.0_f32, false)
            } else {
                let focus = keyed_focus(&self.id, window, cx);
                let hover = hover_state(&self.id, window, cx);
                let pressed_state = window.use_keyed_state(
                    ElementId::from((self.id.clone(), "pressed")),
                    cx,
                    |_, _| false,
                );
                // If disabled mid-press or mid-hover, clear sticky state so re-enabling starts clean.
                if !live {
                    if *pressed_state.read(cx) {
                        pressed_state.update(cx, |v, _| *v = false);
                    }
                    if *hover.read(cx) {
                        hover.update(cx, |v, _| *v = false);
                    }
                }
                let hovered = live && *hover.read(cx);
                let pressed = live && *pressed_state.read(cx);
                let grow: f32 = transition(
                    ElementId::from((self.id.clone(), "grow")),
                    if hovered || pressed { 1.0_f32 } else { 0.0 },
                    Transition::new(KNOB_MORPH).easing(decelerate()),
                    window,
                    cx,
                );
                let stretch: f32 = transition(
                    ElementId::from((self.id.clone(), "stretch")),
                    if pressed { 1.0_f32 } else { 0.0 },
                    Transition::new(KNOB_MORPH).easing(decelerate()),
                    window,
                    cx,
                );
                let show_ring = shows_focus(&focus, window);
                (
                    Some(focus.tab_stop(true)),
                    Some(hover),
                    Some(pressed_state),
                    hovered,
                    pressed,
                    grow,
                    stretch,
                    show_ring,
                )
            };
        let (knob_w, knob_h, centre) = knob_geometry(t, grow, stretch);
        let inner_h = TRACK_H - 2.0;
        let grey = greyed(&self.id, disabled, window, cx);
        let label_colour = mix(p.text, p.text_disabled, grey);
        // True WinUI 3 disabled tokens instead of blanket opacity.
        let track_off_live = if pressed {
            p.toggle_off_pressed
        } else if hovered {
            p.toggle_off_hover
        } else {
            p.toggle_off_fill
        };
        let track_off = mix(track_off_live, gpui::transparent_black(), grey);
        let stroke_off = mix(p.toggle_stroke, p.toggle_stroke_disabled, grey);
        let track_on_live = if pressed {
            p.accent_pressed
        } else if hovered {
            p.accent_hover
        } else {
            p.accent
        };
        let track_on = mix(track_on_live, p.toggle_on_disabled, grey);
        let knob_off_live = if p.high_contrast && (hovered || pressed) {
            p.on_accent
        } else {
            p.toggle_knob_off
        };
        let knob_off_fill = mix(knob_off_live, p.toggle_knob_disabled, grey);
        let knob_on_fill = mix(p.on_accent, p.toggle_knob_disabled, grey);
        let on_change = self.on_change.clone();
        let knob_selector = self.selector.clone();
        let track_selector = self.selector.clone();
        // `centre` is in outer 40 px coordinates; the track's inner content box starts at x = 1.
        let knob_left = (centre - 1.0) - knob_w / 2.0;
        let knob_top = (inner_h - knob_h) / 2.0;
        let knob_radius = knob_h / 2.0;

        let track = div()
            .relative()
            .flex_none()
            .w(px(TRACK_W))
            .h(px(TRACK_H))
            .rounded(px(TRACK_H / 2.0))
            .border_1()
            .border_color(stroke_off.opacity(1.0 - on_fade))
            .bg(track_off)
            .when_some(track_selector, |this, s| {
                this.debug_selector(move || s.format())
            })
            // WinUI 3 accent track + matching stroke cross-fade in over 83 ms linear.
            .child(
                div()
                    .absolute()
                    .top(px(-1.0))
                    .left(px(-1.0))
                    .w(px(TRACK_W))
                    .h(px(TRACK_H))
                    .rounded(px(TRACK_H / 2.0))
                    .bg(track_on)
                    .opacity(on_fade),
            )
            // Knob container: off and on knobs cross-fade by opacity over 83 ms linear while
            // traveling across the track.
            .child(
                div()
                    .absolute()
                    .left(px(knob_left))
                    .top(px(knob_top))
                    .w(px(knob_w))
                    .h(px(knob_h))
                    .rounded(px(knob_radius))
                    .when_some(knob_selector, |this, s| {
                        this.debug_selector(move || s.format_with(".knob"))
                    })
                    .when(on_fade < 1.0, |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(knob_radius))
                                .bg(knob_off_fill)
                                .opacity(1.0 - on_fade),
                        )
                    })
                    .when(on_fade > 0.0, |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(knob_radius))
                                .bg(knob_on_fill)
                                // Subtle `CircleElevationBorderBrush` on the live On knob.
                                .when(!disabled && !p.high_contrast, |this| {
                                    this.border_1().border_color(p.ctrl_stroke)
                                })
                                .opacity(on_fade),
                        )
                    }),
            )
            .when(show_ring, |this| this.child(focus_ring(TRACK_H / 2.0, &p)));

        // Entire Toggle root (including the "Off"/"On" label) is clickable & hoverable.
        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.0))
            .role(Role::Switch)
            .aria_label(self.label)
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .when_some(focus.filter(|_| live), |this, focus| {
                this.cursor_pointer().track_focus(&focus)
            })
            .when_some(hover.filter(|_| live), |this, hover| {
                this.on_hover(set_hover(hover))
            })
            .when_some(pressed_state.as_ref().filter(|_| live), |this, ps| {
                let p_down = ps.clone();
                let p_up = ps.clone();
                let p_out = ps.clone();
                this.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    if !*p_down.read(cx) {
                        p_down.update(cx, |v, _| *v = true);
                        window.refresh();
                    }
                })
                .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                    if *p_up.read(cx) {
                        p_up.update(cx, |v, _| *v = false);
                        window.refresh();
                    }
                })
                .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
                    if *p_out.read(cx) {
                        p_out.update(cx, |v, _| *v = false);
                        window.refresh();
                    }
                })
            })
            .when_some(on_change.filter(|_| live), |this, f| {
                let p_click = pressed_state.clone();
                this.on_click(move |_, window, cx| {
                    if let Some(p_click) = &p_click
                        && *p_click.read(cx)
                    {
                        p_click.update(cx, |v, _| *v = false);
                        window.refresh();
                    }
                    f(!checked, window, cx)
                })
            })
            .child(
                // "Off", the wider word, holds the width; "On" lies over it, to the right.
                // Both are plain strings, which GPUI keeps out of the accessibility tree:
                // screen readers get the switch's name and its toggled state only.
                div()
                    .relative()
                    .min_w(px(24.0))
                    .text_right()
                    .type_body()
                    .text_color(label_colour)
                    .child(div().opacity(1.0 - on_fade).child("Off"))
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .opacity(on_fade)
                            .child("On"),
                    ),
            )
            .child(track)
    }
}

/// A push button's look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonKind {
    /// A raised control: a single 1 px elevation border (`ControlElevationBorderBrush`).
    #[default]
    Standard,
    /// The one main action: flat accent with `AccentControlElevationBorderBrush`.
    Accent,
    /// No fill until the pointer comes (icon buttons in a row).
    Subtle,
    /// WinUI 3 `HyperlinkButton`: accent text, subtle pill hover fill, never underlined.
    Hyperlink,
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
    selector: Option<DebugSelector>,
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
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }

    /// Setting test selector (`setting-<key>`), formatted lazily inside `debug_selector`.
    pub(crate) fn setting_selector(mut self, key: &'static str) -> PushButton {
        self.selector = Some(DebugSelector::setting(key));
        self
    }

    /// Setting test selector (`setting-<key><suffix>`), formatted lazily inside `debug_selector`.
    pub(crate) fn setting_selector_suffix(
        mut self,
        key: &'static str,
        suffix: &'static str,
    ) -> PushButton {
        self.selector = Some(DebugSelector::setting_suffix(key, suffix));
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
        let disabled = self.disabled;
        // An inert button only shows itself; it takes no input and is not announced.
        let inert = self.inert;
        let live = !disabled && !inert;
        let icon_only = self.label.is_none();
        let name = self.accessible_name();
        let focus = live.then(|| {
            match self.focus {
                Some(handle) => handle,
                None => keyed_focus(&self.id, window, cx),
            }
            .tab_stop(true)
        });
        let show_ring = focus.as_ref().is_some_and(|f| shows_focus(f, window));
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
        let pressed_state = (!inert).then(|| {
            window.use_keyed_state(
                ElementId::from((self.id.clone(), "btn-pressed")),
                cx,
                |_, _| false,
            )
        });
        if !live
            && let Some(ps) = &pressed_state
            && *ps.read(cx)
        {
            ps.update(cx, |v, _| *v = false);
        }
        let pressed = live && pressed_state.as_ref().is_some_and(|s| *s.read(cx));
        let radius = RADIUS_CONTROL;
        // Every kind's hover fades in and out (83 ms); a press shows at once. Only run the
        // transition this button kind actually renders.
        let (hover, hovered, lit, fill) = if inert || disabled {
            let rest = match self.kind {
                ButtonKind::Subtle | ButtonKind::Hyperlink => p.subtle_hover.opacity(0.0),
                ButtonKind::Standard if disabled => p.ctrl_disabled,
                _ => p.ctrl,
            };
            (None, false, 0.0_f32, rest)
        } else if self.kind == ButtonKind::Accent {
            let (hover, lit) = hover_fade(&self.id, window, cx);
            let hovered = *hover.read(cx);
            (Some(hover), hovered, lit, p.ctrl)
        } else {
            let hover = hover_state(&self.id, window, cx);
            let hovered = *hover.read(cx);
            let lit_fill = match self.kind {
                ButtonKind::Subtle | ButtonKind::Hyperlink => p.subtle_hover,
                _ => p.ctrl_hover,
            };
            let rest = match self.kind {
                ButtonKind::Subtle | ButtonKind::Hyperlink => lit_fill.opacity(0.0),
                _ => p.ctrl,
            };
            let fill = faded(
                &self.id,
                "button-fill",
                if hovered { lit_fill } else { rest },
                window,
                cx,
            );
            (Some(hover), hovered, 0.0_f32, fill)
        };
        // In Windows High Contrast, hovered/pressed fills are `COLOR_HIGHLIGHT`, so text/icon
        // must switch to `COLOR_HIGHLIGHTTEXT` (`p.on_accent`).
        let hc_lit = p.high_contrast && !disabled && (hovered || pressed);
        let text = match (self.kind, disabled) {
            (_, true) => p.text_disabled,
            (_, false) if hc_lit => p.on_accent,
            (ButtonKind::Accent, false) if pressed => p.on_accent_pressed,
            (ButtonKind::Accent, false) => p.on_accent,
            (ButtonKind::Hyperlink, false) if pressed => p.accent_text_pressed,
            (ButtonKind::Hyperlink, false) if hovered => p.accent_text_hover,
            (ButtonKind::Hyperlink, false) => p.accent_text,
            (_, false) if pressed => p.text_secondary,
            _ => p.text,
        };
        let pressed_std_text = if p.high_contrast {
            p.on_accent
        } else {
            p.text_secondary
        };
        let pressed_link_text = if p.high_contrast {
            p.on_accent
        } else {
            p.accent_text_pressed
        };
        let veil = accent_veil(&p);
        let veiled = self.kind == ButtonKind::Accent && live && !pressed && lit > 0.0;
        let show_std_elev =
            self.kind == ButtonKind::Standard && !disabled && !pressed && !p.high_contrast;
        let show_accent_elev =
            self.kind == ButtonKind::Accent && !disabled && !pressed && !p.high_contrast;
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
                    // WinUI 3 ButtonPadding: 11,5,11,6 (minus 1 px border => 10,4,10,5 inside,
                    // keeping total height 32 and symmetric horizontal inset 11 from outer edge).
                    this.px(px(10.0)).pt(px(4.0)).pb(px(5.0))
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
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            })
            .map(|this| match self.kind {
                ButtonKind::Standard if disabled => {
                    this.bg(p.ctrl_disabled).border_color(p.ctrl_stroke)
                }
                ButtonKind::Standard => this
                    .bg(if pressed { p.ctrl_pressed } else { fill })
                    .border_color(p.ctrl_stroke)
                    .when(live, |this| {
                        this.active(move |s| s.bg(p.ctrl_pressed).text_color(pressed_std_text))
                    }),
                ButtonKind::Accent if disabled => this
                    .bg(p.toggle_on_disabled)
                    .border_color(gpui::transparent_black()),
                ButtonKind::Accent => this
                    .bg(if pressed { p.accent_pressed } else { p.accent })
                    .border_color(if pressed {
                        gpui::transparent_black()
                    } else {
                        p.on_accent_edge
                    })
                    .when(live, |this| {
                        this.active(|s| {
                            s.bg(p.accent_pressed)
                                .border_color(gpui::transparent_black())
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
                    }),
                ButtonKind::Subtle => this
                    .bg(if pressed { p.subtle_pressed } else { fill })
                    .border_color(gpui::transparent_black())
                    .when(live, |this| {
                        this.active(move |s| s.bg(p.subtle_pressed).text_color(pressed_std_text))
                    }),
                ButtonKind::Hyperlink => this
                    .bg(if pressed { p.subtle_pressed } else { fill })
                    .border_color(gpui::transparent_black())
                    .when(live, |this| {
                        this.active(move |s| s.bg(p.subtle_pressed).text_color(pressed_link_text))
                    }),
            })
            .when(show_std_elev, |this| {
                this.child(elevation_overlay(radius, &p))
            })
            .when(show_accent_elev, |this| {
                this.child(accent_elevation_overlay(radius, &p))
            })
            .when_some(hover, |this, hover| this.on_hover(set_hover(hover)))
            .when_some(pressed_state.as_ref().filter(|_| live), |this, ps| {
                let p_down = ps.clone();
                let p_up = ps.clone();
                let p_out = ps.clone();
                this.on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    if !*p_down.read(cx) {
                        p_down.update(cx, |v, _| *v = true);
                        window.refresh();
                    }
                })
                .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                    if *p_up.read(cx) {
                        p_up.update(cx, |v, _| *v = false);
                        window.refresh();
                    }
                })
                .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
                    if *p_out.read(cx) {
                        p_out.update(cx, |v, _| *v = false);
                        window.refresh();
                    }
                })
            })
            .when_some(focus, |this, focus| {
                this.cursor_pointer().track_focus(&focus)
            })
            .when_some(self.on_click.filter(|_| live), |this, f| {
                let p_click = pressed_state.clone();
                this.on_click(move |e, window, cx| {
                    if let Some(p_click) = &p_click
                        && *p_click.read(cx)
                    {
                        p_click.update(cx, |v, _| *v = false);
                        window.refresh();
                    }
                    f(e, window, cx)
                })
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
    use gpui::{
        AppContext as _, Context, IntoElement, Modifiers, MouseButton, Render, TestAppContext,
        VisualTestContext, Window, div, prelude::*, px,
    };
    use gpui_component::Root;

    use super::{
        ButtonKind, PushButton, SWAP_OUT, TRACK_H, TRACK_W, Toggle, knob_geometry, swap_alphas,
    };

    #[test]
    fn knob_geometry_matches_winui3_in_both_states() {
        for (t, expected_centre) in [(0.0_f32, 9.5_f32), (1.0_f32, 29.5_f32)] {
            let (w_rest, h_rest, c_rest) = knob_geometry(t, 0.0, 0.0);
            let (w_hover, h_hover, c_hover) = knob_geometry(t, 1.0, 0.0);
            let (w_press, h_press, c_press) = knob_geometry(t, 1.0, 1.0);

            assert!((w_rest - 12.0).abs() < 1e-5, "t={t}: rest width {w_rest}");
            assert!((h_rest - 12.0).abs() < 1e-5, "t={t}: rest height {h_rest}");
            assert!(
                (c_rest - expected_centre).abs() < 1e-5,
                "t={t}: rest centre {c_rest} != {expected_centre}"
            );

            assert!(
                (w_hover - 14.0).abs() < 1e-5,
                "t={t}: hover width {w_hover}"
            );
            assert!(
                (h_hover - 14.0).abs() < 1e-5,
                "t={t}: hover height {h_hover}"
            );
            assert!(
                (c_hover - expected_centre).abs() < 1e-5,
                "t={t}: hover centre {c_hover}"
            );

            assert!(
                (w_press - 17.0).abs() < 1e-5,
                "t={t}: press width {w_press}"
            );
            assert!(
                (h_press - 14.0).abs() < 1e-5,
                "t={t}: press height {h_press}"
            );

            for (label, w, h, c) in [
                ("rest", w_rest, h_rest, c_rest),
                ("hover", w_hover, h_hover, c_hover),
                ("press", w_press, h_press, c_press),
            ] {
                let left = c - w / 2.0;
                let right = c + w / 2.0;
                assert!(
                    left >= 1.0 && right <= TRACK_W - 1.0,
                    "t={t} {label}: [{left}, {right}] out of [1.0, {}]",
                    TRACK_W - 1.0
                );
                assert!(
                    h > 0.0 && h < TRACK_H - 2.0,
                    "t={t} {label}: height {h} out of inner track {}",
                    TRACK_H - 2.0
                );
            }
        }
    }

    struct ToggleHost {
        checked: bool,
        disabled: bool,
        inert: bool,
    }

    impl Render for ToggleHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let host = cx.entity();
            let toggle = Toggle::new("sw", "Test switch")
                .checked(self.checked)
                .disabled(self.disabled)
                .test_selector("sw")
                .on_change(move |on, _, cx| {
                    host.update(cx, |this, cx| {
                        this.checked = on;
                        cx.notify();
                    });
                });
            let toggle = if self.inert { toggle.inert() } else { toggle };
            div().p_4().child(toggle)
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    #[gpui::test]
    fn toggle_press_and_click_toggle_cleanly(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let mut host_entity = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| ToggleHost {
                checked: false,
                disabled: false,
                inert: false,
            });
            host_entity = Some(host.clone());
            Root::new(host, window, cx)
        });
        draw(cx);
        let track = cx
            .debug_bounds("sw")
            .unwrap_or_else(|| panic!("switch track rendered"));
        cx.simulate_mouse_move(track.center(), None, Modifiers::default());
        draw(cx);
        cx.simulate_mouse_down(track.center(), MouseButton::Left, Modifiers::default());
        draw(cx);
        cx.simulate_mouse_up(track.center(), MouseButton::Left, Modifiers::default());
        draw(cx);
        if let Some(host) = &host_entity {
            assert!(cx.read(|cx| host.read(cx).checked));
        }
    }

    #[gpui::test]
    fn toggle_disabled_mid_press_clears_sticky_stretch(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut host_entity = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| ToggleHost {
                checked: false,
                disabled: false,
                inert: false,
            });
            host_entity = Some(host.clone());
            Root::new(host, window, cx)
        });
        draw(cx);
        let rest_w = f32::from(
            cx.debug_bounds("sw.knob")
                .unwrap_or_else(|| panic!("knob rendered"))
                .size
                .width,
        );
        let track = cx
            .debug_bounds("sw")
            .unwrap_or_else(|| panic!("switch track rendered"));
        cx.simulate_mouse_down(track.center(), MouseButton::Left, Modifiers::default());
        draw(cx);
        let pressed_w = f32::from(
            cx.debug_bounds("sw.knob")
                .unwrap_or_else(|| panic!("knob rendered"))
                .size
                .width,
        );
        assert!(
            pressed_w > rest_w,
            "pressed knob stretches: {pressed_w} > {rest_w}"
        );

        // Disable while pressed (mouse-up never reaches the disabled toggle), then re-enable.
        let host = host_entity.unwrap_or_else(|| panic!("host entity"));
        host.update(cx, |this, cx| {
            this.disabled = true;
            cx.notify();
        });
        draw(cx);
        host.update(cx, |this, cx| {
            this.disabled = false;
            cx.notify();
        });
        draw(cx);
        let after_w = f32::from(
            cx.debug_bounds("sw.knob")
                .unwrap_or_else(|| panic!("knob rendered"))
                .size
                .width,
        );
        assert!(
            (after_w - rest_w).abs() < 0.01,
            "knob returns to rest width ({rest_w}), not sticky pressed ({after_w})"
        );
    }

    #[gpui::test]
    fn inert_toggle_ignores_hover_and_clicks(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut host_entity = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| ToggleHost {
                checked: false,
                disabled: false,
                inert: true,
            });
            host_entity = Some(host.clone());
            Root::new(host, window, cx)
        });
        draw(cx);
        let rest_w = f32::from(
            cx.debug_bounds("sw.knob")
                .unwrap_or_else(|| panic!("knob rendered"))
                .size
                .width,
        );
        let track = cx
            .debug_bounds("sw")
            .unwrap_or_else(|| panic!("switch track rendered"));
        cx.simulate_mouse_move(track.center(), None, Modifiers::default());
        draw(cx);
        let hovered_w = f32::from(
            cx.debug_bounds("sw.knob")
                .unwrap_or_else(|| panic!("knob rendered"))
                .size
                .width,
        );
        assert!(
            (hovered_w - rest_w).abs() < 0.01,
            "inert knob does not swell on hover: {hovered_w} vs {rest_w}"
        );
        cx.simulate_click(track.center(), Modifiers::default());
        draw(cx);
        if let Some(host) = &host_entity {
            assert!(!cx.read(|cx| host.read(cx).checked));
        }
    }

    #[gpui::test]
    fn toggle_label_is_clickable(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let mut host_entity = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| ToggleHost {
                checked: false,
                disabled: false,
                inert: false,
            });
            host_entity = Some(host.clone());
            Root::new(host, window, cx)
        });
        draw(cx);
        let track = cx
            .debug_bounds("sw")
            .unwrap_or_else(|| panic!("switch track rendered"));
        // "Off" label sits 12 px to the left of the 40 px track.
        let label_pt = gpui::point(track.origin.x - px(20.0), track.center().y);
        cx.simulate_click(label_pt, Modifiers::default());
        draw(cx);
        if let Some(host) = &host_entity {
            assert!(
                cx.read(|cx| host.read(cx).checked),
                "clicking On/Off label toggles switch"
            );
        }
    }

    struct ButtonHost;

    impl Render for ButtonHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .p_4()
                .flex()
                .gap(px(8.0))
                .child(
                    PushButton::new("std")
                        .label("Standard")
                        .test_selector("btn-std"),
                )
                .child(
                    PushButton::new("acc")
                        .kind(ButtonKind::Accent)
                        .label("Accent")
                        .test_selector("btn-acc"),
                )
                .child(
                    PushButton::new("lnk")
                        .kind(ButtonKind::Hyperlink)
                        .label("Reset all")
                        .test_selector("btn-lnk"),
                )
        }
    }

    #[gpui::test]
    fn push_buttons_measure_32_tall_across_kinds(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| ButtonHost);
            Root::new(host, window, cx)
        });
        draw(cx);
        for sel in ["btn-std", "btn-acc", "btn-lnk"] {
            let b = cx
                .debug_bounds(sel)
                .unwrap_or_else(|| panic!("{sel} rendered"));
            assert!(
                (f32::from(b.size.height) - 32.0).abs() < 0.01,
                "{sel}: height {} != 32",
                f32::from(b.size.height)
            );
        }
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
