//! Commands and Delay share the tray and overlay geometry. Settings follows WinUI ComboBox.
//! A command slides from its button, a list unrolls over the selected row. Both reverse
//! from the visible frame. Capture commands dismiss immediately.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AccessibleAction, Anchor, AnyElement, App, Bounds, BoxShadow, Context, Div, Edges, ElementId,
    Entity, FocusHandle, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, RenderOnce, Role, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, Subscription, Toggled, Window,
    anchored, canvas, deferred, div, point, px, svg,
};
use snip_geometry::design::menu as m;

use crate::theme::{FONT_TEXT, Palette, RADIUS_CONTROL, TypeRamp as _, palette, text_width};
use crate::widgets::DebugSelector;
use crate::widgets::a11y::A11yExt as _;
use crate::widgets::controls::{Toggle, control_bevel, faded_lines, focus_ring, shows_focus};
use crate::widgets::dial::DelayDial;
use crate::widgets::icon::glyph;
use crate::widgets::keycaps::{CapSize, Keycaps};
use crate::widgets::motion::{
    Channel, Easing, FAST, HOVER_FADE, LIST, MOVING_FADE, NORMAL, Transition, accelerate,
    chevron_dip, decelerate, faded, list_reveal, mix, set_hover_field, track_pressed_field,
    transition,
};
use crate::widgets::scrollbar::ScrollBar;
use crate::widgets::smooth_scroll::SmoothScroll;

/// Height of a separator: 1 DIP with its gap above and below.
const SEP_H: f32 = 1.0 + 2.0 * m::SEPARATOR_GAP;
/// The tallest a list gets before it scrolls.
const MAX_LIST_H: f32 = 348.0;
/// A field's height.
const FIELD_H: f32 = 32.0;
/// A quiet field's strength while disabled (it has no fill to grey).
const QUIET_DISABLED: f32 = 0.55;

/// Leading visual of a menu row.
#[derive(Clone, Default)]
pub enum MenuLeading {
    /// No leading icon: the label starts at 12.
    #[default]
    None,
    /// A 16 px Segoe Fluent Icons glyph.
    Glyph(&'static str),
    /// A 16 px monochrome SVG drawn in the row's icon colour.
    Svg(&'static [u8]),
    /// A 16 px static delay dial (`0.0..=1.0`).
    Dial(f32),
}

impl MenuLeading {
    fn render(self, ink: Hsla) -> Option<AnyElement> {
        match self {
            MenuLeading::None => None,
            MenuLeading::Glyph(code) => Some(glyph(code, 16.0).text_color(ink).into_any_element()),
            MenuLeading::Svg(data) => Some(
                svg()
                    .flex_none()
                    .size(px(16.0))
                    .data(data)
                    .text_color(ink)
                    .into_any_element(),
            ),
            MenuLeading::Dial(frac) => {
                Some(DelayDial::static_dial(frac).ink(ink).into_any_element())
            }
        }
    }
}

/// Callback invoked when a menu row is activated.
pub type MenuAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// One selectable item inside a [`crate::widgets::menu_button::FacetMenuButton`] or
/// [`FacetSelect`].
#[derive(Clone, Default)]
pub struct MenuItem {
    /// The row's visible label (and screen-reader name).
    pub label: SharedString,
    /// Optional leading icon, SVG or dial.
    pub leading: MenuLeading,
    /// Marked with the accent bar.
    pub selected: bool,
    /// Greyed and skipped by pointer and keyboard.
    pub disabled: bool,
    /// Keycaps at the row's right (none: no keys).
    pub keys: Vec<SharedString>,
    /// The keycaps are dimmed (the shortcuts are paused).
    pub keys_dim: bool,
    /// A switch at the row's right, on or off: picking the row turns it, and the menu stays.
    pub switch: Option<bool>,
    /// Picking the row takes the menu away at once, without its fade: the row starts a
    /// capture, which must find nothing of the menu on the screen.
    pub at_once: bool,
    /// Found by tests under this selector.
    pub selector: Option<&'static str>,
    /// Run when clicked or activated with Enter/Space.
    pub on_select: Option<MenuAction>,
}

impl MenuItem {
    /// A plain item titled `label`.
    pub fn new(label: impl Into<SharedString>) -> MenuItem {
        MenuItem {
            label: label.into(),
            ..Self::default()
        }
    }

    /// Leading Segoe Fluent Icons glyph.
    pub(crate) fn glyph(mut self, code: &'static str) -> MenuItem {
        self.leading = MenuLeading::Glyph(code);
        self
    }

    /// Leading 16 px monochrome SVG.
    pub(crate) fn svg(mut self, data: &'static [u8]) -> MenuItem {
        self.leading = MenuLeading::Svg(data);
        self
    }

    /// Leading 16 px static delay dial.
    pub(crate) fn dial(mut self, fraction: f32) -> MenuItem {
        self.leading = MenuLeading::Dial(fraction);
        self
    }

    /// Marks the item as chosen (the accent bar).
    pub(crate) fn selected(mut self, selected: bool) -> MenuItem {
        self.selected = selected;
        self
    }

    /// Disables the item.
    pub(crate) fn disabled(mut self, disabled: bool) -> MenuItem {
        self.disabled = disabled;
        self
    }

    /// Its keys as small keycaps at the right, dimmed when `dim` (the shortcuts paused).
    pub fn keys(mut self, keys: Vec<SharedString>, dim: bool) -> MenuItem {
        self.keys = keys;
        self.keys_dim = dim;
        self
    }

    /// A switch at the right, `on` or off; the menu stays open when the row is picked.
    pub(crate) fn switch(mut self, on: bool) -> MenuItem {
        self.switch = Some(on);
        self
    }

    /// Picking the row takes the menu away at once (a row that starts a capture); any other
    /// pick lets the menu fade out.
    pub(crate) fn closes_at_once(mut self) -> MenuItem {
        self.at_once = true;
        self
    }

    /// Found by tests under `selector`.
    pub(crate) fn test_selector(mut self, selector: &'static str) -> MenuItem {
        self.selector = Some(selector);
        self
    }

    /// Handler run on click or Enter/Space.
    pub(crate) fn on_select(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> MenuItem {
        self.on_select = Some(Rc::new(f));
        self
    }
}

/// An entry in a floating menu.
#[derive(Clone)]
pub enum MenuEntry {
    /// A 1 px line between groups, edge to edge.
    Separator,
    /// An interactive item row.
    Item(MenuItem),
}

// Both the trigger and its deferred menu need the same focus handles across frames.
pub(super) struct PopupSlot {
    // The activation observer lives exactly as long as the popup accepts input.
    open: Option<Subscription>,
    // A closed popup can still be fading. Keep its motion here so a new press can reverse it.
    motion: MenuMotion,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    popup_bounds: Rc<Cell<Bounds<Pixels>>>,
    hovered_ix: Option<usize>,
    focused_ix: Option<usize>,
    menu_focus: FocusHandle,
    trigger_focus: FocusHandle,
    scroll: ScrollHandle,
    pub(super) trigger_hovered: bool,
    pub(super) trigger_pressed: bool,
    quiet_width: Option<(SharedString, bool, u32, f32)>,
}

impl PopupSlot {
    fn new(cx: &mut App) -> Self {
        Self {
            open: None,
            motion: MenuMotion::GONE,
            bounds: Rc::default(),
            popup_bounds: Rc::default(),
            hovered_ix: None,
            focused_ix: None,
            menu_focus: cx.focus_handle(),
            trigger_focus: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(),
            trigger_hovered: false,
            trigger_pressed: false,
            quiet_width: None,
        }
    }

    fn open_with(&mut self, first: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.hovered_ix = None;
        self.focused_ix = first;
        self.scroll.set_offset(point(px(0.), px(0.)));
        // A click in another window never reaches the outside-press handler.
        self.open = Some(cx.observe_window_activation(window, |slot, window, _| {
            if !window.is_window_active() {
                slot.close();
                window.refresh();
            }
        }));
        self.menu_focus.focus(window, cx);
    }

    fn close(&mut self) {
        self.open = None;
        self.hovered_ix = None;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum MenuMetrics {
    Facet,
    SettingsCombo,
}

impl MenuMetrics {
    fn radius(self) -> f32 {
        if self == Self::Facet {
            m::ROW_RADIUS
        } else {
            RADIUS_CONTROL
        }
    }

    fn pad_x(self) -> f32 {
        if self == Self::Facet { m::PAD } else { 5.0 }
    }

    fn row_h(self) -> f32 {
        if self == Self::Facet { m::ROW } else { 32.0 }
    }

    fn row_gap(self) -> f32 {
        if self == Self::Facet { m::ROW_GAP } else { 4.0 }
    }
}

/// The chosen row's 3 × 16 accent bar, at the row's left edge. Switches to
/// `COLOR_HIGHLIGHTTEXT` in High Contrast over a highlighted row (`SettingsCombo` selected
/// or hovered) so it stays visible instead of blending 1:1 into `COLOR_HIGHLIGHT`.
fn accent_bar(p: &Palette, metrics: MenuMetrics, highlighted: bool) -> gpui::Div {
    let (w, h, r) = match metrics {
        MenuMetrics::Facet => m::BAR,
        MenuMetrics::SettingsCombo => (3.0, 16.0, 2.0),
    };
    div()
        .absolute()
        .left_0()
        .top(px((metrics.row_h() - h) / 2.0))
        .w(px(w))
        .h(px(h))
        .rounded(px(r))
        .bg(if p.high_contrast && highlighted {
            p.on_accent
        } else {
            p.accent
        })
}

/// The surface's two shadows at `strength` (0 to 1).
fn fly_shadows(p: &Palette, strength: f32) -> Vec<BoxShadow> {
    let [far, near] = p.fly_shadow;
    vec![
        BoxShadow::new(px(0.0), px(8.0), Hsla::black().opacity(far * strength))
            .blur_radius(px(16.0)),
        BoxShadow::new(px(0.0), px(2.0), Hsla::black().opacity(near * strength))
            .blur_radius(px(4.0)),
    ]
}

// Order enabled rows from the current one, crossing the boundary only if needed.
pub(super) fn step_enabled(
    disabled: impl Iterator<Item = bool>,
    from: Option<usize>,
    forward: bool,
) -> Option<usize> {
    let enabled = disabled
        .enumerate()
        .filter_map(|(ix, off)| (!off).then_some(ix));
    if forward {
        enabled.min_by_key(|&ix| (from.is_some_and(|i| ix <= i), ix))
    } else {
        enabled.max_by_key(|&ix| (from.is_none_or(|i| ix < i), ix))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Opening {
    Command,
    List { chosen: usize },
}

/// Unroll from the chosen row. Remove the clip at rest so the shadow can extend past the list.
fn reveal_band(
    shown: f32,
    row_top: f32,
    content_h: f32,
    metrics: MenuMetrics,
) -> Option<(f32, f32)> {
    if shown >= 1.0 {
        return None;
    }
    let total = content_h.min(MAX_LIST_H) + 2.0 * m::PAD;
    let row_h = metrics.row_h();
    let top = row_top * (1.0 - shown);
    let bottom = row_top + row_h + (total - row_top - row_h).max(0.0) * shown;
    Some((top, bottom))
}

/// A command slides up to its button on close. A list freezes its reveal while fading.
#[derive(Clone, Copy, PartialEq)]
struct MenuMotion {
    alpha: Channel,
    // Commands measure the distance back to the button. Lists measure the fraction uncovered.
    position: Channel,
}

impl MenuMotion {
    const GONE: Self = Self {
        alpha: Channel::at_rest(0.),
        position: Channel::at_rest(0.),
    };

    fn set(&mut self, open: bool, list: bool, snap: bool, now: Instant) {
        if snap {
            // Windows can turn off animation effects mid-flight.
            self.alpha = Channel::at_rest(f32::from(open));
            self.position = Channel::at_rest(f32::from(open && list));
        } else if open && self.alpha.target() == 0. {
            if !self.alpha.running(now) {
                self.position = Channel::at_rest(f32::from(!list));
                if list {
                    // A fresh list starts opaque. Only the band grows, as in the overlay.
                    self.alpha = Channel::at_rest(1.);
                }
            }
            self.alpha.go(1., MOVING_FADE, Easing::Linear, now);
            if list {
                self.position.go(1., LIST, list_reveal(), now);
            } else {
                self.position.go(0., FAST, decelerate(), now);
            }
        } else if !open && self.alpha.target() == 1. {
            if list {
                self.alpha.go(0., FAST, Easing::Linear, now);
                // Closing halfway must never expose another row.
                self.position.hold(now);
            } else {
                self.alpha.go(0., MOVING_FADE, Easing::Linear, now);
                self.position.go(1., FAST, accelerate(), now);
            }
        }
    }

    fn gone(&self, now: Instant) -> bool {
        self.alpha.target() == 0. && !self.alpha.running(now)
    }
}

// Keyboard and pointer share the same action. A switch must stay open for the next toggle.
struct Pick {
    stay: bool,
    at_once: bool,
    action: Option<MenuAction>,
}

impl Pick {
    fn run(&self, slot: &Entity<PopupSlot>, window: &mut Window, cx: &mut App) {
        if !self.stay {
            dismiss(slot, self.at_once, window, cx);
        }
        if let Some(action) = &self.action {
            action(window, cx);
        }
        window.refresh();
    }
}

fn dismiss(slot: &Entity<PopupSlot>, at_once: bool, window: &mut Window, cx: &mut App) {
    slot.update(cx, |s, cx| {
        s.close();
        if at_once {
            // A capture must never see the fading menu.
            s.motion = MenuMotion::GONE;
        }
        // Picks and Escape return to the opener so the next Tab steps from it.
        s.trigger_focus.focus(window, cx);
    });
}

fn menu_key(
    slot: &Entity<PopupSlot>,
    items: &[Option<Pick>],
    e: &KeyDownEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let key = e.keystroke.key.as_str();
    let focused = slot.read(cx).focused_ix;
    match key {
        "left" if e.keystroke.modifiers == gpui::Modifiers::alt() => {
            dismiss(slot, true, window, cx);
        }
        "escape" | "tab" => {
            if key == "escape" {
                cx.stop_propagation();
            } else {
                // Leave plain Tab and Shift+Tab to the window to step from the trigger.
                let m = e.keystroke.modifiers;
                if m.control || m.alt || m.platform || m.function {
                    return;
                }
            }
            dismiss(slot, false, window, cx);
        }
        "enter" | "space" => {
            if key == "space" && e.keystroke.modifiers.alt {
                return;
            }
            cx.stop_propagation();
            if let Some(Some(pick)) = focused.and_then(|ix| items.get(ix)) {
                pick.run(slot, window, cx);
            }
            return;
        }
        "down" | "up" | "home" | "end" => {
            cx.stop_propagation();
            let from = if matches!(key, "home" | "end") {
                None
            } else {
                focused
            };
            slot.update(cx, |s, _| {
                s.hovered_ix = None;
                s.focused_ix = step_enabled(
                    items.iter().map(Option::is_none),
                    from,
                    matches!(key, "down" | "home"),
                );
            });
        }
        _ => return,
    }
    window.refresh();
}

struct Row {
    item: MenuItem,
    ix: usize,
    count: usize,
    gap_above: bool,
    listbox: bool,
    leaving: bool,
    hovered: bool,
    focused: bool,
    active_descendant: bool,
}

impl Row {
    fn over(&self) -> bool {
        self.hovered && !self.item.disabled && !self.leaving
    }

    fn base(
        &self,
        id: &ElementId,
        metrics: MenuMetrics,
        p: &Palette,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let item = &self.item;
        let over = self.over();
        let combo = metrics == MenuMetrics::SettingsCombo;
        let radius = metrics.radius();
        let left = match item.leading {
            MenuLeading::None if combo => 11.,
            MenuLeading::None => m::LABEL_BARE,
            _ => m::ICON.0,
        };
        let role = if self.listbox {
            Role::ListBoxOption
        } else if item.switch.is_some() {
            Role::MenuItemCheckBox
        } else {
            Role::MenuItem
        };
        let base = div()
            .id(id.clone())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(m::LABEL - m::ICON.1))
            .h(px(metrics.row_h()))
            .when(self.gap_above, |this| this.mt(px(metrics.row_gap())))
            .pl(px(left))
            .pr(px(if combo { 11. } else { m::RIGHT }))
            .when(combo, |this| this.pt(px(5.)).pb(px(7.)))
            .rounded(px(radius))
            .type_body()
            .whitespace_nowrap()
            .role(role)
            .aria_label(item.label.clone())
            .aria_selected(item.selected)
            .when_some(item.switch, |this, on| {
                this.aria_toggled(if on { Toggled::True } else { Toggled::False })
            })
            .when(!item.keys.is_empty(), |this| {
                this.aria_keyshortcuts(item.keys.join("+"))
            })
            .when(self.active_descendant, |this| this.aria_active_descendant())
            .aria_position_in_set(self.ix + 1)
            .aria_size_of_set(self.count)
            .when_some(item.selector, |this, s| {
                this.debug_selector(move || s.into())
            });
        if combo {
            // WinUI keeps the selection lit at rest and darkens it on hover, without a hairline.
            let target = match (item.selected, over) {
                (true, true) => p.subtle_pressed,
                (false, false) => p.subtle_hover.opacity(0.),
                _ => p.subtle_hover,
            };
            let bg = faded(id, "combo-fill", target, window, cx);
            return base.when(bg.a > 0., |this| this.bg(bg));
        }
        // Match the overlay's immediate highlight and 83 ms fade on exit.
        let lit = transition(
            ElementId::from((id.clone(), "lit")),
            f32::from(over),
            Transition::new(if over { Duration::ZERO } else { HOVER_FADE }).easing(decelerate()),
            window,
            cx,
        )
        .clamp(0., 1.);
        base.when(lit > 0., |this| {
            this.bg(p.row_hover.opacity(lit)).child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(radius))
                    .border_1()
                    .border_color(p.row_line.opacity(lit)),
            )
        })
    }

    fn pick(&self) -> Option<Pick> {
        (!self.leaving && !self.item.disabled).then(|| Pick {
            stay: self.item.switch.is_some(),
            at_once: self.item.at_once,
            action: self.item.on_select.clone(),
        })
    }
}

fn render_row(
    id: &ElementId,
    slot: &Entity<PopupSlot>,
    row: Row,
    metrics: MenuMetrics,
    p: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> impl gpui::Element + gpui::Styled {
    let ix = row.ix;
    let row_id = ElementId::from((id.clone(), SharedString::from(format!("row-{ix}"))));
    let over = row.over();
    let base = row.base(&row_id, metrics, p, window, cx);
    let pick = row.pick();
    let item = row.item;
    let disabled = item.disabled;
    let combo = metrics == MenuMetrics::SettingsCombo;
    let hc_highlighted = p.high_contrast && !disabled && (over || (combo && item.selected));
    let ink = if disabled {
        p.text_disabled
    } else if hc_highlighted {
        p.on_accent
    } else {
        p.text
    };
    let press_text = if p.high_contrast {
        p.on_accent
    } else {
        p.text_secondary
    };
    let press = match (combo, item.selected) {
        (false, _) => p.row_press,
        (true, true) => p.subtle_hover,
        (true, false) => p.subtle_pressed,
    };
    base.text_color(ink)
        .when_some(pick, |this, pick| {
            let slot_hover = slot.clone();
            let slot_click = slot.clone();
            this.cursor_pointer()
                .on_hover(move |over, window, cx| {
                    slot_hover.update(cx, |s, _| {
                        if *over {
                            s.hovered_ix = Some(ix);
                        } else if s.hovered_ix == Some(ix) {
                            s.hovered_ix = None;
                        }
                    });
                    window.refresh();
                })
                .active(move |s| s.bg(press).text_color(press_text))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    pick.run(&slot_click, window, cx);
                })
        })
        .when(item.selected, |this| {
            this.child(accent_bar(p, metrics, hc_highlighted))
        })
        .when_some(item.leading.render(ink), |this, el| this.child(el))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(item.label.clone()),
        )
        .when(!item.keys.is_empty(), |this| {
            this.child(
                Keycaps::new(item.keys)
                    .id(ElementId::from((row_id.clone(), "keys")))
                    .size(CapSize::Small)
                    .dim(item.keys_dim),
            )
        })
        .when_some(item.switch, |this, on| {
            this.child(
                Toggle::new(ElementId::from((row_id.clone(), "switch")), item.label)
                    .checked(on)
                    .disabled(disabled)
                    .inert(),
            )
        })
        .when(row.focused, |this| {
            this.child(focus_ring(metrics.radius(), p))
        })
        .a11y_disabled(disabled)
}

pub(super) struct Popup {
    id: ElementId,
    pub(super) slot: Entity<PopupSlot>,
    anchor: Anchor,
    opening: Opening,
    metrics: MenuMetrics,
    width: f32,
    tnum: bool,
    selector: Option<DebugSelector>,
}

impl Popup {
    pub(super) fn command(
        id: ElementId,
        anchor: Anchor,
        width: f32,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let slot =
            window.use_keyed_state(ElementId::from((id.clone(), "menu-slot")), cx, |_, cx| {
                PopupSlot::new(cx)
            });
        Self {
            id,
            slot,
            anchor,
            opening: Opening::Command,
            metrics: MenuMetrics::Facet,
            width,
            tnum: false,
            selector: None,
        }
    }

    pub(super) fn open(&self, cx: &App) -> bool {
        self.slot.read(cx).open.is_some()
    }

    pub(super) fn trigger(
        &self,
        el: Stateful<Div>,
        first: impl Fn(&App, bool) -> Option<usize> + Clone + 'static,
        cx: &App,
    ) -> Stateful<Div> {
        let slot = &self.slot;
        let focus = &slot.read(cx).trigger_focus;
        let open = self.open(cx);
        let pointer = slot.clone();
        let initial = match self.opening {
            Opening::List { chosen } => Some(chosen),
            Opening::Command => None,
        };
        let key = slot.clone();
        let key_first = first.clone();
        let mut el = el
            .cursor_pointer()
            .track_focus(focus)
            .on_hover(set_hover_field(
                slot.clone(),
                |s| s.trigger_hovered,
                |s, b| s.trigger_hovered = b,
            ))
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                pointer.update(cx, |s, cx| {
                    s.trigger_pressed = true;
                    // Outside-press capture can close this menu before the trigger gets the press.
                    if open || s.open.is_some() {
                        s.close();
                    } else {
                        s.open_with(initial, window, cx);
                    }
                });
                window.refresh();
            })
            .on_key_down(move |e, window, cx| {
                if e.keystroke.key == "space" && e.keystroke.modifiers.alt {
                    return;
                }
                let last = match e.keystroke.key.as_str() {
                    "enter" | "space" | "down" => false,
                    "up" => true,
                    _ => return,
                };
                cx.stop_propagation();
                let ix = key_first(cx, last);
                key.update(cx, |s, cx| s.open_with(ix, window, cx));
                window.refresh();
            });
        for action in [
            AccessibleAction::Click,
            AccessibleAction::Expand,
            AccessibleAction::Collapse,
        ] {
            let slot = slot.clone();
            let first = first.clone();
            el = el.on_a11y_action(action, move |_, window, cx| {
                let open = slot.read(cx).open.is_some();
                if open && action != AccessibleAction::Expand {
                    slot.update(cx, |s, _| s.close());
                } else if !open && action != AccessibleAction::Collapse {
                    let ix = first(cx, false);
                    slot.update(cx, |s, cx| s.open_with(ix, window, cx));
                } else {
                    return;
                }
                window.refresh();
            });
        }
        track_pressed_field(
            el,
            slot,
            |s| s.trigger_pressed,
            |s, b| s.trigger_pressed = b,
            false,
        )
    }

    pub(super) fn render(
        self,
        trigger: Stateful<Div>,
        disabled: bool,
        build: impl FnOnce(&App) -> Vec<MenuEntry>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let slot = self.slot.read(cx);
        let trigger = trigger.when(shows_focus(&slot.trigger_focus, window), |this| {
            this.child(focus_ring(RADIUS_CONTROL, &palette(cx)))
        });
        let bounds = slot.bounds.clone();
        let popup_bounds = slot.popup_bounds.clone();
        let open = slot.open.is_some();
        let gone = slot.motion.gone(cx.background_executor().now());
        let closing = !open && slot.motion != MenuMotion::GONE && !gone;
        let scroll_slot = self.slot.clone();
        let on_scroll = move |e: &gpui::ScrollEvent, phase, window: &mut Window, cx: &mut App| {
            let d = e.delta.pixel_delta(window.line_height());
            if phase == gpui::DispatchPhase::Capture
                && d.y != px(0.)
                && (!e.delta.precise() || d.x.abs() <= d.y.abs())
                && !window.has_active_prompt()
                && !popup_bounds.get().contains(&e.position)
            {
                dismiss(&scroll_slot, false, window, cx);
                window.refresh();
            }
        };
        let measure = canvas(
            move |b, _, _| {
                if !closing {
                    bounds.set(b)
                }
            },
            move |_, (), window, _| {
                if open {
                    window.on_mouse_event(on_scroll);
                }
            },
        )
        .absolute()
        .inset_0();
        let base = if self.opening == Opening::Command {
            div().child(trigger.child(measure))
        } else {
            // Measure outside the bevel so bordered and borderless fields line up identically.
            div()
                .relative()
                .child(trigger.a11y_disabled(disabled))
                .child(measure)
        };
        base.flex_none()
            .when_some(self.surface(build, window, cx), |this, menu| {
                this.child(menu)
            })
    }

    fn surface(
        &self,
        build: impl FnOnce(&App) -> Vec<MenuEntry>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let slot = self.slot.read(cx);
        let list = self.opening != Opening::Command;
        let open = slot.open.is_some();
        if !open && slot.motion == MenuMotion::GONE {
            return None;
        }
        let now = cx.background_executor().now();
        let mut motion = slot.motion;
        let opening = open && motion.alpha.target() == 0.;
        motion.set(open, list, cx.reduce_motion(), now);
        if motion.gone(now) {
            self.slot.update(cx, |s, _| s.motion = MenuMotion::GONE);
            return None;
        }
        if motion != slot.motion {
            self.slot.update(cx, |s, _| s.motion = motion);
        }
        if motion.alpha.running(now) || motion.position.running(now) {
            window.request_animation_frame();
        }
        let alpha = motion.alpha.value(now).clamp(0., 1.);
        let position = motion.position.value(now).clamp(0., 1.);
        let metrics = self.metrics;
        let bounds = self.slot.read(cx).bounds.get();
        let x = match self.anchor {
            Anchor::TopRight | Anchor::BottomRight => bounds.right(),
            _ => bounds.left(),
        };
        let mut margins = Edges::all(px(8.));
        let mut band = None;
        let mut y = bounds.bottom() + px(4.);
        // A full shadow under a partial reveal or fade would leave a dark slab.
        let strength = if list { alpha * position } else { alpha };
        let entries = build(cx);
        let count = entries.len();
        let (body, height) = self.body(entries, window, cx, strength);
        if let Opening::List { chosen } = self.opening {
            // Lists have no separators. If the selection disappeared, align the first row.
            let ix = if chosen < count { chosen } else { 0 };
            let top = ix as f32 * (metrics.row_h() + metrics.row_gap());
            // Keep the entire chosen row visible even past the first screen.
            let visible = top.min(MAX_LIST_H - metrics.row_h());
            if opening {
                self.slot
                    .read(cx)
                    .scroll
                    .set_offset(point(px(0.), px(visible - top)));
            }
            // Centre the chosen row over the field even when their heights differ.
            let row = m::PAD + visible;
            y = bounds.top() - px(row + (metrics.row_h() - FIELD_H) / 2.);
            // Delay sits 4 DIPs down. The usual 8 DIP inset would expose a sliver of it.
            margins.top = px(0.);
            band = reveal_band(position, row, height, metrics);
        }
        let surface = match band {
            Some((top, bottom)) => div()
                .relative()
                .top(px(top))
                .h(px(bottom - top))
                .overflow_hidden()
                .rounded(px(m::RADIUS))
                .child(div().relative().top(px(-top)).child(body)),
            None => div()
                .when(!list, |this| this.relative().top(px(-m::SLIDE * position)))
                .child(body),
        }
        .opacity(alpha);
        let surface = if list {
            div()
                .when_some(self.selector.clone(), |this, s| {
                    this.debug_selector(move || s.format_with("-list"))
                })
                .child(surface)
                .into_any_element()
        } else {
            surface.into_any_element()
        };
        Some(
            deferred(
                anchored()
                    .anchor(self.anchor)
                    .position(point(x, y))
                    .snap_to_window_with_margin(margins)
                    .child(surface),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn rows(
        &self,
        entries: Vec<MenuEntry>,
        p: &Palette,
        window: &mut Window,
        cx: &mut App,
    ) -> (Vec<AnyElement>, Vec<Option<Pick>>, f32) {
        let slot = &self.slot;
        let metrics = self.metrics;
        let listbox = self.opening != Opening::Command;
        let snap = slot.read(cx);
        let leaving = snap.open.is_none();
        let show_kb_ring = shows_focus(&snap.menu_focus, window);
        let hovered_ix = snap.hovered_ix;
        let focused_ix = snap.focused_ix;
        let count = entries
            .iter()
            .filter(|e| matches!(e, MenuEntry::Item(_)))
            .count();
        let mut picks = Vec::with_capacity(count);
        let mut height = 0.;
        let mut rows = Vec::with_capacity(entries.len());
        let mut after_row = false;
        for entry in entries {
            match entry {
                MenuEntry::Separator => {
                    height += SEP_H;
                    after_row = false;
                    rows.push(
                        div()
                            .flex_none()
                            .h(px(1.0))
                            .mx(px(-metrics.pad_x()))
                            .my(px(m::SEPARATOR_GAP))
                            .bg(p.divider)
                            .into_any_element(),
                    );
                }
                MenuEntry::Item(item) => {
                    // Separators take up space but never count for keys or Narrator.
                    let ix = picks.len();
                    let row = Row {
                        item,
                        ix,
                        count,
                        gap_above: after_row,
                        listbox,
                        leaving,
                        hovered: hovered_ix == Some(ix),
                        focused: show_kb_ring && focused_ix == Some(ix),
                        // Narrator needs the active row even when the keyboard ring is hidden.
                        active_descendant: !leaving && focused_ix == Some(ix),
                    };
                    height += metrics.row_h() + if after_row { metrics.row_gap() } else { 0. };
                    picks.push(row.pick());
                    rows.push(
                        render_row(&self.id, slot, row, metrics, p, window, cx).into_any_element(),
                    );
                    after_row = true;
                }
            }
        }
        (rows, picks, height)
    }

    fn body(
        &self,
        entries: Vec<MenuEntry>,
        window: &mut Window,
        cx: &mut App,
        strength: f32,
    ) -> (AnyElement, f32) {
        let p = palette(cx);
        let id = &self.id;
        let (rows, picks, height) = self.rows(entries, &p, window, cx);
        let slot = &self.slot;
        let metrics = self.metrics;
        let listbox = self.opening != Opening::Command;
        let snap = slot.read(cx);
        let leaving = snap.open.is_none();
        let menu_focus = &snap.menu_focus;
        let menu_scroll = &snap.scroll;
        let scrollable = height > MAX_LIST_H;
        let slot_keys = slot.clone();
        let slot_out = slot.clone();
        let close_outside = move |_: &gpui::MouseDownEvent, window: &mut Window, cx: &mut App| {
            slot_out.update(cx, |s, _| s.close());
            window.refresh();
        };
        let surface_stroke = match metrics {
            MenuMetrics::Facet => p.fly_stroke,
            MenuMetrics::SettingsCombo => p.flyout_stroke,
        };
        let body = div()
            .id(ElementId::from((id.clone(), "surface")))
            .relative()
            .flex()
            .flex_col()
            .w(px(self.width))
            .px(px(metrics.pad_x()))
            .py(px(m::PAD))
            .rounded(px(m::RADIUS))
            .bg(p.fly)
            .shadow(fly_shadows(&p, strength * strength * strength))
            .font_family(FONT_TEXT)
            .when(self.tnum, |this| this.tnum())
            .when(scrollable, |this| {
                this.max_h(px(MAX_LIST_H + m::PAD * 2.0))
                    .track_scroll(menu_scroll)
                    .overflow_y_scroll()
            })
            .when(!leaving, |this| {
                this.occlude()
                    .track_focus(menu_focus)
                    .role(if listbox { Role::ListBox } else { Role::Menu })
                    .on_key_down(move |e, window, cx| menu_key(&slot_keys, &picks, e, window, cx))
            })
            .children(rows)
            // The 1 px edge, drawn over the padding rather than taking room inside it.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(m::RADIUS))
                    .border_1()
                    .border_color(surface_stroke),
            );

        let popup_bounds = snap.popup_bounds.clone();
        let track_popup = canvas(
            // Only what shows while the list still unrolls.
            move |b, w, _| popup_bounds.set(b.intersect(&w.content_mask().bounds)),
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0();
        let body = if scrollable {
            // The overlay scrollbar is a sibling. A press on it is still inside the menu.
            div()
                .relative()
                .when(!leaving, |this| {
                    this.on_mouse_down_out(close_outside).child(track_popup)
                })
                .child(SmoothScroll::new(
                    ElementId::from((id.clone(), "scroll")),
                    menu_scroll,
                    body,
                ))
                .child(ScrollBar::vertical(
                    ElementId::from((id.clone(), "scrollbar")),
                    menu_scroll,
                ))
                .into_any_element()
        } else {
            body.when(!leaving, |this| {
                this.on_mouse_down_out(close_outside).child(track_popup)
            })
            .into_any_element()
        };

        (body, height)
    }
}

/// Lazy item builder for [`FacetSelect::lazy_items`]: runs only while the drop-down is open.
type SelectItemsBuilder = Box<dyn FnOnce(&App) -> Vec<MenuItem>>;

/// A Facet drop-down that opens its list over the field, its chosen row over the field (as
/// Windows 11's ComboBox does). A form field by default (Settings); [`FacetSelect::delay`]
/// makes it a bar's quiet control that hugs its label (Home's delay).
#[derive(IntoElement)]
pub struct FacetSelect {
    id: ElementId,
    name: SharedString,
    label: Option<SharedString>,
    build: SelectItemsBuilder,
    selected: Option<usize>,
    width: f32,
    disabled: bool,
    tnum: bool,
    dial_fraction: Option<f32>,
    selector: Option<DebugSelector>,
}

/// What a quiet field holds beside its label: its padding (10 at the left, 9 at the right),
/// the dial (16) and its gap (8), the chevron's gap (8 and 2) and the chevron (10).
const QUIET_CHROME: f32 = 10.0 + 16.0 + 8.0 + 8.0 + 2.0 + 10.0 + 9.0;

impl FacetSelect {
    /// Creates a drop-down keyed by `id`, announced to screen readers as `name`.
    pub fn new(id: impl Into<ElementId>, name: impl Into<SharedString>) -> FacetSelect {
        FacetSelect {
            id: id.into(),
            name: name.into(),
            label: None,
            build: Box::new(|_| Vec::new()),
            selected: None,
            width: 200.0,
            disabled: false,
            tnum: false,
            dial_fraction: None,
            selector: None,
        }
    }

    /// Sets the currently displayed label and builds the drop-down options lazily only while
    /// the list is open.
    pub(crate) fn lazy_items(
        mut self,
        label: Option<impl Into<SharedString>>,
        build: impl FnOnce(&App) -> Vec<MenuItem> + 'static,
    ) -> FacetSelect {
        self.label = label.map(Into::into);
        self.build = Box::new(build);
        self
    }

    /// Sets the chosen option index.
    pub(crate) fn selected(mut self, selected: Option<usize>) -> FacetSelect {
        self.selected = selected;
        self
    }

    /// Label shown when `selected` is `None`.
    pub(crate) fn placeholder(mut self, text: impl Into<SharedString>) -> FacetSelect {
        self.label.get_or_insert_with(|| text.into());
        self
    }

    /// A form field's width in DIPs.
    pub fn width(mut self, width: f32) -> FacetSelect {
        self.width = width;
        self
    }

    /// Delay stays flush right as its label changes. A nonzero dial arms the accent wash,
    /// outline and semibold label together.
    pub(crate) fn delay(mut self, fraction: f32) -> Self {
        self.dial_fraction = Some(fraction);
        self.tnum = true;
        self
    }

    /// Greyed and non-interactive.
    pub(crate) fn disabled(mut self, disabled: bool) -> FacetSelect {
        self.disabled = disabled;
        self
    }

    /// Uses tabular numerals (`tnum`) in both the field label and the open drop-down rows.
    pub(crate) fn tnum(mut self) -> FacetSelect {
        self.tnum = true;
        self
    }

    /// Test selector for `VisualTestContext::debug_bounds`.
    pub(crate) fn test_selector(mut self, selector: impl Into<SharedString>) -> FacetSelect {
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }

    /// Setting test selector (`setting-<key>`), formatted lazily inside `debug_selector`.
    pub(crate) fn setting_selector(mut self, key: &'static str) -> FacetSelect {
        self.selector = Some(DebugSelector::setting(key));
        self
    }

    fn width_for_label(
        &self,
        label: &SharedString,
        armed: bool,
        slot: &Entity<PopupSlot>,
        window: &mut Window,
        cx: &mut App,
    ) -> f32 {
        if self.dial_fraction.is_none() {
            return self.width;
        }
        // Reuse DirectWrite's measurement until the label, its weight or the display scale changes.
        let scale = window.scale_factor().to_bits();
        let width = match &slot.read(cx).quiet_width {
            Some((text, bold, dpi, width)) if text == label && *bold == armed && *dpi == scale => {
                *width
            }
            _ => {
                let weight = if armed {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                };
                let width = text_width(label, 14., weight, window);
                slot.update(cx, |s, _| {
                    s.quiet_width = Some((label.clone(), armed, scale, width))
                });
                width
            }
        };
        // Let the toolbar make room over 250 ms without truncating the new label.
        transition(
            ElementId::from((self.id.clone(), "hug")),
            QUIET_CHROME + width,
            Transition::new(NORMAL).easing(decelerate()),
            window,
            cx,
        )
    }

    fn fill(
        &self,
        hovered: bool,
        is_pressed: bool,
        p: &Palette,
        window: &mut Window,
        cx: &mut App,
    ) -> (Hsla, Hsla) {
        let (rest, lit, pressed) = if self.dial_fraction.is_some() {
            let rest = if p.high_contrast {
                p.quiet
            } else {
                gpui::transparent_black()
            };
            (rest, p.subtle_hover, p.subtle_pressed)
        } else {
            (p.ctrl, p.ctrl_hover, p.ctrl_pressed)
        };
        let fill = if is_pressed {
            pressed
        } else {
            faded(
                &self.id,
                "select-fill",
                if hovered { lit } else { rest },
                window,
                cx,
            )
        };
        (fill, pressed)
    }

    fn field(&self, slot: &Entity<PopupSlot>, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        let p = palette(cx);
        let id = &self.id;
        let s = slot.read(cx);
        let open = s.open.is_some();
        let hovered = s.trigger_hovered || open;
        let is_pressed = s.trigger_pressed;
        let quiet = self.dial_fraction.is_some();
        let armed = self.dial_fraction.is_some_and(|f| f > 0.);
        let label = self.label.clone().unwrap_or_default();
        let width = self.width_for_label(&label, armed, slot, window, cx);
        let mut amount = |key: &'static str, enabled: bool| {
            transition(
                ElementId::from((id.clone(), key)),
                f32::from(enabled),
                Transition::new(FAST).easing(decelerate()),
                window,
                cx,
            )
            .clamp(0., 1.)
        };
        let armed_mix = if quiet {
            amount("armed-mix", armed)
        } else {
            0.
        };
        // The bevel, ink and fill grey together over 167 ms, as on a push button.
        let grey = amount("greyed", self.disabled);
        let (base_fill, pressed) = self.fill(hovered, is_pressed, &p, window, cx);
        let (fill, label_colour, chevron_colour) = self.field_colours(
            &p,
            base_fill,
            (hovered, is_pressed, armed),
            (armed_mix, grey),
        );
        let raised = 1.0 - grey;
        let chevron_y = chevron_dip(id, is_pressed, window, cx);

        self.frame(width, fill, raised, is_pressed, armed_mix, &p)
            .role(Role::ComboBox)
            .aria_label(self.name.clone())
            .aria_value(label.clone())
            .aria_expanded(open)
            .when_some(self.selector.clone(), |this, s| {
                this.debug_selector(move || s.format())
            })
            .when(!self.disabled, |this| {
                this.active(move |s| s.bg(pressed).shadow(Vec::new()))
            })
            .when(quiet && grey > 0.0, |this| {
                this.opacity(1.0 - (1.0 - QUIET_DISABLED) * grey)
            })
            .when_some(self.dial_fraction, |this, frac| {
                this.child(DelayDial::animated(id.clone(), frac).ink(label_colour))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(!quiet, |this| this.truncate())
                    .whitespace_nowrap()
                    .type_body()
                    .when(self.tnum, |this| this.tnum())
                    .when(armed, |this| this.font_weight(FontWeight::SEMIBOLD))
                    .text_color(label_colour)
                    .child(label),
            )
            .child(
                glyph(glyph::CHEVRON_DOWN, if quiet { 10.0 } else { 12.0 })
                    .relative()
                    .top(px(chevron_y))
                    .when(quiet, |this| this.ml(px(2.0)))
                    .text_color(chevron_colour),
            )
    }

    fn field_colours(
        &self,
        p: &Palette,
        mut fill: Hsla,
        (hovered, is_pressed, armed): (bool, bool, bool),
        (armed_mix, grey): (f32, f32),
    ) -> (Hsla, Hsla, Hsla) {
        if self.dial_fraction.is_none() {
            fill = mix(fill, p.ctrl_disabled, grey);
        }
        let lit = p.high_contrast && !self.disabled && (hovered || is_pressed || armed);
        fill = match (p.high_contrast, armed && !self.disabled) {
            (true, true) => p.accent,
            (true, false) => fill,
            (false, _) => fill.blend(p.accent.opacity(p.accent_soft.a * armed_mix)),
        };
        let label = match (lit, is_pressed, armed) {
            (true, _, _) => p.on_accent,
            (false, true, _) => p.text_secondary,
            (false, false, true) => p.accent_text,
            (false, false, false) => p.text,
        };
        let chev = if lit { p.on_accent } else { p.text_secondary };
        let greyed = |ink| mix(ink, p.text_disabled, grey);
        (fill, greyed(label), greyed(chev))
    }

    fn frame(
        &self,
        width: f32,
        fill: Hsla,
        raised: f32,
        is_pressed: bool,
        armed_mix: f32,
        p: &Palette,
    ) -> Stateful<Div> {
        div()
            .id(self.id.clone())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .w(px(width))
            .h(px(FIELD_H))
            .rounded(px(RADIUS_CONTROL))
            .bg(fill)
            .map(|this| {
                if self.dial_fraction.is_some() {
                    this.gap(px(8.0))
                        .pl(px(10.0))
                        .pr(px(9.0))
                        .when(armed_mix > 0.0, |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded(px(RADIUS_CONTROL))
                                    .border_1()
                                    .border_color(p.accent_edge.opacity(armed_mix)),
                            )
                        })
                } else {
                    this.gap(px(9.0))
                        .pl(px(10.0))
                        .pr(px(10.0))
                        .border_1()
                        .border_color(p.ctrl_stroke)
                        .when(raised > 0.0 && !is_pressed, |this| {
                            this.shadow(faded_lines(control_bevel(p), raised))
                        })
                }
            })
    }
}

impl RenderOnce for FacetSelect {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let selected = self.selected;
        let chosen = selected.unwrap_or(0);
        let slot = window.use_keyed_state(
            ElementId::from((self.id.clone(), "select-slot")),
            cx,
            |_, cx| PopupSlot::new(cx),
        );
        let s = slot.read(cx);
        if self.disabled && (s.open.is_some() || s.trigger_hovered || s.trigger_pressed) {
            slot.update(cx, |s, _| {
                s.close();
                s.trigger_pressed = false;
                s.trigger_hovered = false;
            });
        }
        let trigger = self.field(&slot, window, cx);
        let width = f32::from(slot.read(cx).bounds.get().size.width).max(m::LIST_MIN_WIDTH);
        let (anchor, metrics) = if self.dial_fraction.is_some() {
            (Anchor::TopRight, MenuMetrics::Facet)
        } else {
            (Anchor::TopLeft, MenuMetrics::SettingsCombo)
        };
        let popup = Popup {
            id: self.id,
            slot,
            anchor,
            metrics,
            opening: Opening::List { chosen },
            width,
            tnum: self.tnum,
            selector: self.selector,
        };
        let trigger = trigger.when(!self.disabled, |el| {
            popup.trigger(el, move |_, _| Some(chosen), cx)
        });
        popup.render(
            trigger,
            self.disabled,
            move |cx| {
                (self.build)(cx)
                    .into_iter()
                    .enumerate()
                    .map(|(ix, it)| MenuEntry::Item(it.selected(selected == Some(ix))))
                    .collect()
            },
            window,
            cx,
        )
    }
}

#[cfg(test)]
mod tests;
