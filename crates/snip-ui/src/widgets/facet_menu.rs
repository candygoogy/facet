//! Facet's floating menu and drop-down list, one family with the overlay's menus and the tray
//! menu: the same geometry, read from
//! [`snip_geometry::design::menu`] (8 corners, 4 of padding, 36-DIP rows 2 apart with corners
//! of 4, the icon from 12 to 28 and the label from 40, edge-to-edge separators), a 3 × 16
//! accent bar on the chosen row, and acrylic's resting colour as the surface. It serves Home's
//! New options and "…", the delay list, the Settings folder's "…" and every Settings
//! drop-down.
//!
//! A row may carry keycaps (small, dimmed while the shortcuts are paused) or a switch (the
//! menu stays open when it turns). The row under the pointer lights at once (fill and
//! hairline) and fades out over 83 ms on the decelerate curve; there is no gliding pill and
//! no row stagger. Arrow keys move a double focus ring. Motion is the renderer's table:
//! a command menu slides 8 DIPs from its button over 167 ms on the decelerate curve, fading
//! in evenly over 83 ms, and leaves the same way back; a list is revealed from its chosen row
//! outwards over 204 ms on Snipping Tool's reveal curve, without a fade, as the overlay's mode
//! menu, and fades out where it is over 167 ms. A picked row's menu does too; only a row that
//! starts a capture
//! ([`MenuItem::closes_at_once`]) takes its menu away at once, as the tray's do. With
//! Windows' "Animation effects" off, menus come and go at once.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AccessibleAction, Anchor, AnyElement, App, Bounds, BoxShadow, Context, Edges, ElementId,
    Entity, FocusHandle, FontWeight, Hsla, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, ParentElement as _, Pixels, RenderOnce, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Toggled, Window, anchored, canvas,
    deferred, div, point, px, svg,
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
    chevron_dip, decelerate, faded, list_reveal, mix, transition,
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
#[derive(Clone)]
pub enum MenuLeading {
    /// No leading icon: the label starts at 12.
    None,
    /// A 16 px Segoe Fluent Icons glyph.
    Glyph(&'static str),
    /// A 16 px monochrome SVG drawn in the row's icon colour.
    Svg(&'static [u8]),
    /// A 16 px static delay dial (`0.0..=1.0`).
    Dial(f32),
}

/// Callback invoked when a menu row is activated.
pub type MenuAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// One selectable item inside a [`crate::widgets::menu_button::FacetMenuButton`] or
/// [`FacetSelect`].
#[derive(Clone)]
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
            leading: MenuLeading::None,
            selected: false,
            disabled: false,
            keys: Vec::new(),
            keys_dim: false,
            switch: None,
            at_once: false,
            selector: None,
            on_select: None,
        }
    }

    /// Leading Segoe Fluent Icons glyph.
    pub fn glyph(mut self, code: &'static str) -> MenuItem {
        self.leading = MenuLeading::Glyph(code);
        self
    }

    /// Leading 16 px monochrome SVG.
    pub fn svg(mut self, data: &'static [u8]) -> MenuItem {
        self.leading = MenuLeading::Svg(data);
        self
    }

    /// Leading 16 px static delay dial.
    pub fn dial(mut self, fraction: f32) -> MenuItem {
        self.leading = MenuLeading::Dial(fraction);
        self
    }

    /// Marks the item as chosen (the accent bar).
    pub fn selected(mut self, selected: bool) -> MenuItem {
        self.selected = selected;
        self
    }

    /// Disables the item.
    pub fn disabled(mut self, disabled: bool) -> MenuItem {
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
    pub fn switch(mut self, on: bool) -> MenuItem {
        self.switch = Some(on);
        self
    }

    /// Picking the row takes the menu away at once (a row that starts a capture); any other
    /// pick lets the menu fade out.
    pub fn closes_at_once(mut self) -> MenuItem {
        self.at_once = true;
        self
    }

    /// Found by tests under `selector`.
    pub fn test_selector(mut self, selector: &'static str) -> MenuItem {
        self.selector = Some(selector);
        self
    }

    /// Handler run on click or Enter/Space.
    pub fn on_select(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> MenuItem {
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

/// State held per keyed menu or select instance across frames.
pub(crate) struct PopupSlot {
    pub(crate) open: bool,
    /// The surface is on screen: open, or fading away after it closed.
    pub(crate) shown: bool,
    /// The last closing was a pick that starts a capture: the menu went at once, without its
    /// fade.
    pub(crate) instant: bool,
    /// Trigger bounds measured on the last frame (in window coordinates).
    pub(crate) trigger_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Index into interactive items currently hovered by the pointer.
    pub(crate) hovered_ix: Option<usize>,
    /// Index into interactive items currently focused by keyboard.
    pub(crate) focused_ix: Option<usize>,
    /// Focus handle for the open menu surface.
    pub(crate) menu_focus: FocusHandle,
    /// Focus handle for the trigger button (restored on Escape).
    pub(crate) trigger_focus: FocusHandle,
    /// Scroll state for lists taller than [`MAX_LIST_H`].
    pub(crate) scroll: ScrollHandle,
    /// Closes the popup when the window loses activation.
    pub(crate) deactivation: Option<Subscription>,
    /// Whether the trigger control is currently hovered by the pointer.
    pub(crate) trigger_hovered: bool,
    /// Whether the trigger control is currently pressed with the primary button.
    pub(crate) trigger_pressed: bool,
    /// Cached measured text width for quiet selects: `(label, armed, scale_bits, text_width)`.
    quiet_width: Option<(SharedString, bool, u32, f32)>,
    /// The surface's last frame (tests).
    #[cfg(test)]
    last_pose: Option<MenuPose>,
}

impl PopupSlot {
    pub(crate) fn new(cx: &mut App) -> PopupSlot {
        PopupSlot {
            open: false,
            shown: false,
            instant: false,
            trigger_bounds: Rc::new(Cell::new(Bounds::default())),
            hovered_ix: None,
            focused_ix: None,
            menu_focus: cx.focus_handle(),
            trigger_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            deactivation: None,
            trigger_hovered: false,
            trigger_pressed: false,
            quiet_width: None,
            #[cfg(test)]
            last_pose: None,
        }
    }

    pub(crate) fn open_with(
        &mut self,
        initial_focus: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open = true;
        self.shown = true;
        self.instant = false;
        self.hovered_ix = None;
        self.focused_ix = initial_focus;
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        let sub = cx.observe_window_activation(window, |slot, window, _| {
            if !window.is_window_active() {
                slot.close();
                window.refresh();
            }
        });
        self.deactivation = Some(sub);
        self.menu_focus.focus(window, cx);
    }

    pub(crate) fn click_trigger(
        &mut self,
        rendered_open: bool,
        initial_focus: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The surface's outside press runs in capture, before this button's
        // bubble handler. It may already have closed the menu we clicked.
        if rendered_open || self.open {
            self.close();
        } else {
            self.open_with(initial_focus, window, cx);
        }
    }

    /// Closes the menu with its fade (Esc, a click elsewhere, the trigger again, a pick).
    pub(crate) fn close(&mut self) {
        self.open = false;
        self.instant = false;
        self.hovered_ix = None;
        self.deactivation = None;
    }

    /// Closes the menu at once: a row that starts a capture was picked.
    pub(crate) fn close_now(&mut self) {
        self.close();
        self.instant = true;
    }
}

/// Visual & layout metrics for a floating menu or drop-down surface.
///
/// [`MenuMetrics::Facet`] uses the shared `snip_geometry::design::menu` geometry so Home's
/// command menus and quiet delay list match the overlay and tray menus. [`MenuMetrics::SettingsCombo`]
/// aligns Settings `ComboBox` drop-downs with native WinUI 3 `ComboBoxItem` metrics (32 px rows,
/// 8 px corner radius, `SurfaceStrokeColorFlyout` border, resting selected fill, no hover hairline).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum MenuMetrics {
    /// Shared Facet command menu / quiet delay list geometry (`snip_geometry::design::menu`).
    #[default]
    Facet,
    /// Native WinUI 3 Settings ComboBox drop-down geometry.
    SettingsCombo,
}

impl MenuMetrics {
    fn pad_x(self) -> f32 {
        match self {
            MenuMetrics::Facet => m::PAD,
            MenuMetrics::SettingsCombo => 5.0,
        }
    }

    fn pad_y(self) -> f32 {
        match self {
            MenuMetrics::Facet => m::PAD,
            MenuMetrics::SettingsCombo => 4.0,
        }
    }

    fn row_h(self) -> f32 {
        match self {
            MenuMetrics::Facet => m::ROW,
            MenuMetrics::SettingsCombo => 32.0,
        }
    }

    fn row_gap(self) -> f32 {
        match self {
            MenuMetrics::Facet => m::ROW_GAP,
            MenuMetrics::SettingsCombo => 4.0,
        }
    }

    fn row_radius(self) -> f32 {
        match self {
            MenuMetrics::Facet => m::ROW_RADIUS,
            MenuMetrics::SettingsCombo => RADIUS_CONTROL,
        }
    }

    fn surface_radius(self) -> f32 {
        m::RADIUS
    }

    fn label_bare_pl(self) -> f32 {
        match self {
            MenuMetrics::Facet => m::LABEL_BARE,
            MenuMetrics::SettingsCombo => 11.0,
        }
    }

    fn row_pr(self) -> f32 {
        match self {
            MenuMetrics::Facet => m::RIGHT,
            MenuMetrics::SettingsCombo => 11.0,
        }
    }
}

/// The top of each item row, from the top of the rows (inside the padding), and the rows'
/// whole height.
fn measure_entries(entries: &[MenuEntry], metrics: MenuMetrics) -> (Vec<f32>, f32) {
    let mut y = 0.0_f32;
    let mut item_tops = Vec::new();
    let mut after_row = false;
    for entry in entries {
        match entry {
            MenuEntry::Separator => {
                y += SEP_H;
                after_row = false;
            }
            MenuEntry::Item(_) => {
                if after_row {
                    y += metrics.row_gap();
                }
                item_tops.push(y);
                y += metrics.row_h();
                after_row = true;
            }
        }
    }
    (item_tops, y)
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

/// Finds the next enabled item index stepping forwards or back, wrapping around.
fn step_enabled(disabled: &[bool], from: Option<usize>, forward: bool) -> Option<usize> {
    let n = disabled.len();
    if n == 0 {
        return None;
    }
    let start = match (from, forward) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(i), true) => (i + 1) % n,
        (Some(i), false) => (i + n - 1) % n,
    };
    (0..n)
        .map(|offset| {
            if forward {
                (start + offset) % n
            } else {
                (start + n - offset) % n
            }
        })
        .find(|&ix| !disabled[ix])
}

/// How a surface opens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Opening {
    /// A command menu: it slides [`m::SLIDE`] down from its button above it over 167 ms,
    /// fading in over the first 83.
    Command,
    /// A list over its field: revealed from the chosen item's row outwards over 204 ms, on
    /// Snipping Tool's reveal curve, without a fade.
    List {
        /// The chosen item.
        chosen: usize,
    },
}

/// A selection past the first screen opens on the last fully visible row.
fn visible_top(row_top: f32, metrics: MenuMetrics) -> f32 {
    row_top.min(MAX_LIST_H - metrics.row_h())
}

/// The band of a list shown `shown` of the way through its reveal, from the top and bottom
/// of the chosen row (whose top is `row_top`) to the whole list of `content_h` (as tall as
/// it shows, scrolling past [`MAX_LIST_H`]); `None` once it is fully open, so that no clip
/// is left to cut the list's shadows.
fn reveal_band(
    shown: f32,
    row_top: f32,
    content_h: f32,
    metrics: MenuMetrics,
) -> Option<(f32, f32)> {
    if shown >= 1.0 {
        return None;
    }
    let total = content_h.min(MAX_LIST_H) + 2.0 * metrics.pad_y();
    let row_h = metrics.row_h();
    let top = row_top * (1.0 - shown);
    let bottom = (row_top + row_h) + (total - row_top - row_h).max(0.0) * shown;
    Some((top, bottom.max(top)))
}

/// A menu's motion, each part on its own (opacity, the command menu's slide, the list's
/// reveal from its row), so that a menu closed or opened again half-way goes on from what is
/// on the screen in every part: no jump, and no row the reveal had not uncovered yet.
#[derive(Clone, Copy, Debug, PartialEq)]
struct MenuMotion {
    open: bool,
    /// Opacity, 0 to 1.
    alpha: Channel,
    /// The command menu's slide: 1 is [`m::SLIDE`] up towards its button, 0 in place.
    slide: Channel,
    /// The list's reveal from its chosen row: 0 the row alone, 1 the whole list.
    reveal: Channel,
}

/// One frame of a [`MenuMotion`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct MenuPose {
    alpha: f32,
    slide: f32,
    reveal: f32,
}

impl MenuMotion {
    /// Not on the screen.
    const GONE: MenuMotion = MenuMotion {
        open: false,
        alpha: Channel::at_rest(0.0),
        slide: Channel::at_rest(1.0),
        reveal: Channel::at_rest(0.0),
    };
    /// Open and at rest.
    const OPEN: MenuMotion = MenuMotion {
        open: true,
        alpha: Channel::at_rest(1.0),
        slide: Channel::at_rest(0.0),
        reveal: Channel::at_rest(1.0),
    };

    /// The menu opens or closes at `now`. A command menu fades in evenly over [`MOVING_FADE`]
    /// and slides [`m::SLIDE`] from its button over [`FAST`] on the decelerate curve; a list
    /// is revealed from its chosen row over [`LIST`] without a fade. Closing is the renderer's
    /// too: a command menu fades out evenly over [`MOVING_FADE`] as it slides back towards its
    /// button on the accelerate curve; a list stays where it is, over the band it shows, and
    /// so fades over [`FAST`].
    /// `at_once` (a pick that starts a capture, or "Animation effects" off) skips the motion.
    fn set(&mut self, open: bool, opening: Opening, at_once: bool, now: Instant) {
        if at_once {
            *self = if open { Self::OPEN } else { Self::GONE };
            return;
        }
        if open == self.open {
            return;
        }
        self.open = open;
        if !open {
            match opening {
                Opening::Command => {
                    self.alpha.go(0.0, MOVING_FADE, Easing::Linear, now);
                    self.slide.go(1.0, FAST, accelerate(), now);
                }
                Opening::List { .. } => {
                    self.alpha.go(0.0, FAST, Easing::Linear, now);
                    self.slide.hold(now);
                }
            }
            self.reveal.hold(now);
            return;
        }
        let fresh = !self.alpha.running(now) && self.alpha.value(now) <= 0.0;
        match opening {
            Opening::Command => {
                if fresh {
                    self.reveal = Channel::at_rest(1.0);
                    self.slide = Channel::at_rest(1.0);
                }
                self.alpha.go(1.0, MOVING_FADE, Easing::Linear, now);
                self.slide.go(0.0, FAST, decelerate(), now);
            }
            Opening::List { .. } => {
                if fresh {
                    // A list shows at full strength from its first frame: only its band grows.
                    self.alpha = Channel::at_rest(1.0);
                    self.slide = Channel::at_rest(0.0);
                    self.reveal = Channel::at_rest(0.0);
                }
                self.alpha.go(1.0, MOVING_FADE, Easing::Linear, now);
                self.reveal.go(1.0, LIST, list_reveal(), now);
            }
        }
    }

    fn pose(&self, now: Instant) -> MenuPose {
        MenuPose {
            alpha: self.alpha.value(now).clamp(0.0, 1.0),
            slide: self.slide.value(now).clamp(0.0, 1.0),
            reveal: self.reveal.value(now).clamp(0.0, 1.0),
        }
    }

    fn running(&self, now: Instant) -> bool {
        self.alpha.running(now) || self.slide.running(now) || self.reveal.running(now)
    }

    /// Lands every part at once ("Animation effects" turned off while it moves).
    fn settle(&mut self) {
        self.alpha.settle();
        self.slide.settle();
        self.reveal.settle();
    }

    /// Closed and faded away.
    fn gone(&self, now: Instant) -> bool {
        !self.open && !self.alpha.running(now) && self.alpha.target() <= 0.0
    }
}

/// How a picked row leaves its menu.
#[derive(Clone, Copy, PartialEq)]
enum OnPick {
    /// A switch row: the menu stays.
    Stay,
    /// The menu fades out.
    Close,
    /// The menu goes at once (the row starts a capture).
    CloseNow,
}

impl OnPick {
    fn of(item: &MenuItem) -> OnPick {
        if item.switch.is_some() {
            OnPick::Stay
        } else if item.at_once {
            OnPick::CloseNow
        } else {
            OnPick::Close
        }
    }
}

/// Runs a picked item: a switch row keeps the menu open; any other closes it, with its fade
/// unless the row starts a capture.
fn pick(
    slot: &Entity<PopupSlot>,
    on_pick: OnPick,
    action: Option<&MenuAction>,
    window: &mut Window,
    cx: &mut App,
) {
    if on_pick != OnPick::Stay {
        slot.update(cx, |s, _| {
            if on_pick == OnPick::CloseNow {
                s.close_now();
            } else {
                s.close();
            }
        });
        // The focus goes back to what opened the menu, as on Escape (WinUI's menus and combo
        // boxes), so the next Tab moves on from there.
        let trigger = slot.read(cx).trigger_focus.clone();
        trigger.focus(window, cx);
    }
    if let Some(f) = action {
        f(window, cx);
    }
    window.refresh();
}

/// One row of a menu.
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

fn render_row(
    id: &ElementId,
    slot: &Entity<PopupSlot>,
    row: Row,
    metrics: MenuMetrics,
    p: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> impl gpui::Element {
    let Row {
        item,
        ix,
        count,
        gap_above,
        listbox,
        leaving,
        hovered,
        focused,
        active_descendant,
    } = row;
    const ROW_IDS: [&str; 16] = [
        "row-0", "row-1", "row-2", "row-3", "row-4", "row-5", "row-6", "row-7", "row-8", "row-9",
        "row-10", "row-11", "row-12", "row-13", "row-14", "row-15",
    ];
    let row_key: SharedString = ROW_IDS
        .get(ix)
        .copied()
        .map(SharedString::new_static)
        .unwrap_or_else(|| SharedString::from(format!("row-{ix}")));
    let row_id = ElementId::from((id.clone(), row_key));
    let disabled = item.disabled;
    let over = hovered && !disabled && !leaving;
    let combo = metrics == MenuMetrics::SettingsCombo;
    // ComboBox uses WinUI 3 SubtleFillColor* states (selected rests on SubtleFillColorSecondary,
    // selected+hover shifts to SubtleFillColorTertiary, no hover hairline). Facet command menus
    // keep the overlay-matched row hover + hairline.
    let lit: f32 = transition(
        ElementId::from((row_id.clone(), "lit")),
        if over { 1.0_f32 } else { 0.0 },
        Transition::new(if over { Duration::ZERO } else { HOVER_FADE }).easing(decelerate()),
        window,
        cx,
    )
    .clamp(0.0, 1.0);
    let combo_bg = if combo {
        let target = if item.selected {
            if over {
                p.subtle_pressed
            } else {
                p.subtle_hover
            }
        } else if over {
            p.subtle_hover
        } else {
            p.subtle_hover.opacity(0.0)
        };
        Some(faded(&row_id, "combo-fill", target, window, cx))
    } else {
        None
    };
    let hc_highlighted = p.high_contrast && !disabled && (over || (combo && item.selected));
    let ink = if disabled {
        p.text_disabled
    } else if hc_highlighted {
        p.on_accent
    } else {
        p.text
    };
    let leading: Option<AnyElement> = match item.leading {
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
        MenuLeading::Dial(frac) => Some(DelayDial::static_dial(frac).ink(ink).into_any_element()),
    };
    let has_icon = leading.is_some();
    let keeps_open = item.switch.is_some();
    let on_pick = OnPick::of(&item);
    let slot_hover = slot.clone();
    let slot_click = slot.clone();
    let action = item.on_select.clone();
    let row_hover = p.row_hover;
    let row_line = p.row_line;
    let press_ink = if p.high_contrast {
        p.on_accent
    } else {
        p.text_secondary
    };
    let (press, press_text) = if combo {
        (
            if item.selected {
                p.subtle_hover
            } else {
                p.subtle_pressed
            },
            press_ink,
        )
    } else {
        (p.row_press, press_ink)
    };
    let row_radius = metrics.row_radius();
    let key_shortcut = (!item.keys.is_empty()).then(|| item.keys.join("+"));
    div()
        .id(row_id.clone())
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(m::LABEL - m::ICON.1))
        .h(px(metrics.row_h()))
        .when(gap_above, |this| this.mt(px(metrics.row_gap())))
        .pl(px(if has_icon {
            m::ICON.0
        } else {
            metrics.label_bare_pl()
        }))
        .pr(px(metrics.row_pr()))
        .when(combo, |this| this.pt(px(5.0)).pb(px(7.0)))
        .rounded(px(row_radius))
        .type_body()
        .text_color(ink)
        .whitespace_nowrap()
        .role(if listbox {
            Role::ListBoxOption
        } else if keeps_open {
            Role::MenuItemCheckBox
        } else {
            Role::MenuItem
        })
        .aria_label(item.label.clone())
        .aria_selected(item.selected)
        .when_some(item.switch, |this, on| {
            this.aria_toggled(if on { Toggled::True } else { Toggled::False })
        })
        .when_some(key_shortcut, |this, shortcut| {
            this.aria_keyshortcuts(shortcut)
        })
        .when(active_descendant, |this| this.aria_active_descendant())
        .aria_position_in_set(ix + 1)
        .aria_size_of_set(count)
        .when_some(item.selector, |this, s| {
            this.debug_selector(move || s.into())
        })
        .map(|this| {
            if let Some(bg) = combo_bg {
                this.when(bg.a > 0.0, |this| this.bg(bg))
            } else if lit > 0.0 {
                this.bg(row_hover.opacity(lit)).child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(row_radius))
                        .border_1()
                        .border_color(row_line.opacity(lit)),
                )
            } else {
                this
            }
        })
        .when(!disabled && !leaving, |this| {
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
                    pick(&slot_click, on_pick, action.as_ref(), window, cx);
                })
        })
        .when(item.selected, |this| {
            this.child(accent_bar(p, metrics, hc_highlighted))
        })
        .when_some(leading, |this, el| this.child(el))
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
        .when(focused, |this| this.child(focus_ring(row_radius, p)))
        .a11y_disabled(disabled)
}

/// Renders the floating surface of a menu or list, while it is open or fading away; `None`
/// once it has gone.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_surface(
    id: &ElementId,
    slot: &Entity<PopupSlot>,
    entries: Vec<MenuEntry>,
    width: f32,
    opening: Opening,
    metrics: MenuMetrics,
    tnum: bool,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    let p = palette(cx);
    let snap = slot.read(cx);
    let open = snap.open;
    let was_shown = snap.shown;
    let at_once = snap.instant || cx.reduce_motion();
    let now = cx.background_executor().now();
    let motion =
        window.use_keyed_state(ElementId::from((id.clone(), "menu-motion")), cx, |_, _| {
            MenuMotion::GONE
        });
    let mut state = *motion.read(cx);
    let before = state;
    state.set(open, opening, at_once, now);
    if cx.reduce_motion() {
        state.settle();
    }
    if state != before {
        motion.update(cx, |m, _| *m = state);
    }
    if state.gone(now) {
        if was_shown && !open {
            slot.update(cx, |s, _| s.shown = false);
        }
        return None;
    }
    if state.running(now) {
        window.request_animation_frame();
    }
    let pose = state.pose(now);
    #[cfg(test)]
    slot.update(cx, |s, _| s.last_pose = Some(pose));
    let leaving = !open;
    // The shadow grows with the surface, so no dark slab shows while it fades or unrolls.
    let strength = pose.alpha * pose.reveal;

    let snap = slot.read(cx);
    let hovered_ix = snap.hovered_ix;
    let focused_ix = snap.focused_ix;
    let menu_focus = snap.menu_focus.clone();
    let trigger_focus = snap.trigger_focus.clone();
    let menu_scroll = snap.scroll.clone();
    let show_kb_ring = shows_focus(&menu_focus, window);
    let listbox = matches!(opening, Opening::List { .. });
    let (item_tops, content_h) = measure_entries(&entries, metrics);
    if open
        && !before.open
        && let Opening::List { chosen } = opening
    {
        let top = item_tops.get(chosen).copied().unwrap_or_default();
        menu_scroll.set_offset(point(px(0.), px(visible_top(top, metrics) - top)));
    }

    // What the keyboard needs of each item: disabled, how a pick leaves the menu, its action.
    let item_meta: Vec<(bool, OnPick, Option<MenuAction>)> = entries
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Item(it) => Some((it.disabled, OnPick::of(it), it.on_select.clone())),
            MenuEntry::Separator => None,
        })
        .collect();
    let count = item_meta.len();

    let mut ix = 0usize;
    let mut after_row = false;
    let mut rows: Vec<AnyElement> = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            MenuEntry::Separator => {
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
                let row = Row {
                    item,
                    ix,
                    count,
                    gap_above: after_row,
                    listbox,
                    leaving,
                    hovered: hovered_ix == Some(ix),
                    focused: show_kb_ring && focused_ix == Some(ix),
                    active_descendant: !leaving && focused_ix == Some(ix),
                };
                rows.push(render_row(id, slot, row, metrics, &p, window, cx).into_any_element());
                ix += 1;
                after_row = true;
            }
        }
    }

    let scrollable = content_h > MAX_LIST_H;
    let slot_keys = slot.clone();
    let slot_out = slot.clone();
    let disabled: Vec<bool> = item_meta.iter().map(|(d, _, _)| *d).collect();

    let surface_radius = metrics.surface_radius();
    let surface_stroke = match metrics {
        MenuMetrics::Facet => p.fly_stroke,
        MenuMetrics::SettingsCombo => p.flyout_stroke,
    };
    let body = div()
        .id(ElementId::from((id.clone(), "surface")))
        .relative()
        .flex()
        .flex_col()
        .w(px(width))
        .px(px(metrics.pad_x()))
        .py(px(metrics.pad_y()))
        .rounded(px(surface_radius))
        .bg(p.fly)
        .shadow(fly_shadows(&p, strength * strength * strength))
        .font_family(FONT_TEXT)
        .when(tnum, |this| this.tnum())
        .when(scrollable, |this| {
            this.max_h(px(MAX_LIST_H + metrics.pad_y() * 2.0))
                .track_scroll(&menu_scroll)
                .overflow_y_scroll()
        })
        .when(!leaving, |this| {
            this.occlude()
                .track_focus(&menu_focus)
                .role(if listbox { Role::ListBox } else { Role::Menu })
                .on_key_down(move |e: &KeyDownEvent, window, cx| {
                    // (forward, from the start or the end rather than the focused row)
                    let step = match e.keystroke.key.as_str() {
                        "escape" | "tab" => {
                            // Leave Tab to the window so it steps from the field, in either
                            // direction. Neither key picks the highlighted row.
                            if e.keystroke.key == "escape" {
                                cx.stop_propagation();
                            } else {
                                let m = e.keystroke.modifiers;
                                if m.control || m.alt || m.platform || m.function {
                                    return;
                                }
                            }
                            slot_keys.update(cx, |s, _| s.close());
                            trigger_focus.focus(window, cx);
                            window.refresh();
                            return;
                        }
                        "enter" | "space" => {
                            cx.stop_propagation();
                            let ix = slot_keys.read(cx).focused_ix;
                            if let Some(ix) = ix
                                && let Some((false, on_pick, action)) = item_meta.get(ix)
                            {
                                pick(&slot_keys, *on_pick, action.as_ref(), window, cx);
                            }
                            return;
                        }
                        "down" => (true, false),
                        "up" => (false, false),
                        "home" => (true, true),
                        "end" => (false, true),
                        _ => return,
                    };
                    cx.stop_propagation();
                    let (forward, from_end) = step;
                    slot_keys.update(cx, |s, _| {
                        s.hovered_ix = None;
                        let from = if from_end { None } else { s.focused_ix };
                        s.focused_ix = step_enabled(&disabled, from, forward);
                    });
                    window.refresh();
                })
        })
        .children(rows)
        // The 1 px edge, drawn over the padding rather than taking room inside it.
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(surface_radius))
                .border_1()
                .border_color(surface_stroke),
        );

    let body = if scrollable {
        div()
            .relative()
            .when(!leaving, |this| {
                this.on_mouse_down_out(move |_, window, cx| {
                    slot_out.update(cx, |s, _| s.close());
                    window.refresh();
                })
            })
            .child(SmoothScroll::new(
                ElementId::from((id.clone(), "scroll")),
                &menu_scroll,
                body,
            ))
            .child(ScrollBar::vertical(
                ElementId::from((id.clone(), "scrollbar")),
                &menu_scroll,
            ))
            .into_any_element()
    } else {
        body.when(!leaving, |this| {
            this.on_mouse_down_out(move |_, window, cx| {
                slot_out.update(cx, |s, _| s.close());
                window.refresh();
            })
        })
        .into_any_element()
    };

    let surface = match opening {
        Opening::Command => div()
            .relative()
            .top(px(-m::SLIDE * pose.slide))
            .opacity(pose.alpha)
            .child(body),
        Opening::List { chosen } => {
            let top = item_tops.get(chosen).copied().unwrap_or_default();
            let row_top = visible_top(top, metrics) + metrics.pad_y();
            match reveal_band(pose.reveal, row_top, content_h, metrics) {
                // Fully open: nothing clips the surface, so its shadows show.
                None => div().opacity(pose.alpha).child(body),
                Some((top, bottom)) => div()
                    .relative()
                    .top(px(top))
                    .h(px(bottom - top))
                    .opacity(pose.alpha)
                    .overflow_hidden()
                    .rounded(px(surface_radius))
                    .child(div().relative().top(px(-top)).child(body)),
            }
        }
    };
    Some(surface.into_any_element())
}

/// Lazy item builder for [`FacetSelect::lazy_items`]: runs only while the drop-down is open.
type SelectItemsBuilder = Box<dyn FnOnce(&App) -> Vec<MenuItem>>;

/// Either pre-built items or a lazy builder with a pre-known selected label (zero allocations
/// while the drop-down is closed).
enum SelectItems {
    Static(Vec<MenuItem>),
    Lazy {
        label: Option<SharedString>,
        build: SelectItemsBuilder,
    },
}

/// A Facet drop-down that opens its list over the field, its chosen row over the field (as
/// Windows 11's ComboBox does). A form field by default (Settings); [`FacetSelect::quiet`]
/// makes it a bar's quiet control that hugs its label (Home's delay).
#[derive(IntoElement)]
pub struct FacetSelect {
    id: ElementId,
    name: SharedString,
    items: SelectItems,
    selected: Option<usize>,
    placeholder: Option<SharedString>,
    width: f32,
    quiet: bool,
    lifted: bool,
    anchor: Anchor,
    disabled: bool,
    armed: bool,
    tnum: bool,
    dial_fraction: Option<f32>,
    selector: Option<DebugSelector>,
}

/// What a quiet field holds beside its label: its padding (10 at the left, 9 at the right),
/// the dial (16) and its gap (8), the chevron's gap (8 and 2) and the chevron (10).
pub const QUIET_CHROME: f32 = 10.0 + 16.0 + 8.0 + 8.0 + 2.0 + 10.0 + 9.0;

impl FacetSelect {
    /// Creates a drop-down keyed by `id`, announced to screen readers as `name`.
    pub fn new(id: impl Into<ElementId>, name: impl Into<SharedString>) -> FacetSelect {
        FacetSelect {
            id: id.into(),
            name: name.into(),
            items: SelectItems::Static(Vec::new()),
            selected: None,
            placeholder: None,
            width: 200.0,
            quiet: false,
            lifted: false,
            anchor: Anchor::TopLeft,
            disabled: false,
            armed: false,
            tnum: false,
            dial_fraction: None,
            selector: None,
        }
    }

    /// Sets the selectable options eagerly.
    pub fn items(mut self, items: Vec<MenuItem>) -> FacetSelect {
        self.items = SelectItems::Static(items);
        self
    }

    /// Sets the currently displayed label and builds the drop-down options lazily only while
    /// the list is open (zero `Vec<MenuItem>` / closure allocations while closed).
    pub fn lazy_items(
        mut self,
        label: Option<impl Into<SharedString>>,
        build: impl FnOnce(&App) -> Vec<MenuItem> + 'static,
    ) -> FacetSelect {
        self.items = SelectItems::Lazy {
            label: label.map(Into::into),
            build: Box::new(build),
        };
        self
    }

    /// Sets the chosen option index.
    pub fn selected(mut self, selected: Option<usize>) -> FacetSelect {
        self.selected = selected;
        self
    }

    /// Label shown when `selected` is `None`.
    pub fn placeholder(mut self, text: impl Into<SharedString>) -> FacetSelect {
        self.placeholder = Some(text.into());
        self
    }

    /// A form field's width in DIPs.
    pub fn width(mut self, width: f32) -> FacetSelect {
        self.width = width;
        self
    }

    /// A bar's quiet control (no edge, a faint fill) as wide as its label, never cut; it
    /// grows or shrinks to a new label over 250 ms.
    pub fn quiet(mut self) -> FacetSelect {
        self.quiet = true;
        self
    }

    /// Gives a label-hugging [`FacetSelect::quiet`] control crisp standard WinUI 3 button
    /// chrome (`ControlFillColorDefault`, `ControlStrokeColorDefault`, and bottom bevel
    /// flattening on press) while preserving its armed accent tint and label-hugging width.
    pub fn lifted(mut self) -> FacetSelect {
        self.lifted = true;
        self
    }

    /// Horizontal edge the open list aligns to (`Anchor::TopLeft` by default; `Anchor::TopRight`
    /// keeps right-aligned toolbar dropdowns flush with their trigger's right edge).
    pub fn anchor(mut self, anchor: Anchor) -> FacetSelect {
        self.anchor = anchor;
        self
    }

    /// Greyed and non-interactive.
    pub fn disabled(mut self, disabled: bool) -> FacetSelect {
        self.disabled = disabled;
        self
    }

    /// The accent's wash, edge and text on the field (a capture delay is armed).
    pub fn armed(mut self, armed: bool) -> FacetSelect {
        self.armed = armed;
        self
    }

    /// Uses tabular numerals (`tnum`) in both the field label and the open drop-down rows.
    pub fn tnum(mut self) -> FacetSelect {
        self.tnum = true;
        self
    }

    /// Shows an animated [`DelayDial`] at the start of the field.
    pub fn dial(mut self, fraction: f32) -> FacetSelect {
        self.dial_fraction = Some(fraction);
        self
    }

    /// Test selector for `VisualTestContext::debug_bounds`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> FacetSelect {
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }

    /// Setting test selector (`setting-<key>`), formatted lazily inside `debug_selector`.
    pub(crate) fn setting_selector(mut self, key: &'static str) -> FacetSelect {
        self.selector = Some(DebugSelector::setting(key));
        self
    }
}

impl RenderOnce for FacetSelect {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let id = self.id.clone();
        let slot =
            window.use_keyed_state(ElementId::from((id.clone(), "select-slot")), cx, |_, cx| {
                PopupSlot::new(cx)
            });
        let (open, shown, raw_hovered, raw_pressed, trigger_focus, bounds_cell) = {
            let s = slot.read(cx);
            (
                s.open,
                s.shown,
                s.trigger_hovered,
                s.trigger_pressed,
                s.trigger_focus.clone().tab_stop(true),
                Rc::clone(&s.trigger_bounds),
            )
        };
        let show_ring = shows_focus(&trigger_focus, window);

        if self.disabled && (open || raw_pressed || raw_hovered) {
            slot.update(cx, |s, _| {
                if s.open {
                    s.close();
                }
                s.trigger_pressed = false;
                s.trigger_hovered = false;
            });
        }
        let open = open && !self.disabled;
        let shown = shown && (!self.disabled || !cx.reduce_motion());
        let hovered = (raw_hovered || open) && !self.disabled;
        let is_pressed = !self.disabled && raw_pressed;
        let armed = self.armed;
        let quiet = self.quiet;
        let lifted = self.lifted;
        let metrics = if quiet {
            MenuMetrics::Facet
        } else {
            MenuMetrics::SettingsCombo
        };
        let armed_mix: f32 = if quiet || armed {
            transition(
                ElementId::from((id.clone(), "armed-mix")),
                if armed { 1.0_f32 } else { 0.0 },
                Transition::new(FAST).easing(decelerate()),
                window,
                cx,
            )
            .clamp(0.0, 1.0)
        } else {
            0.0
        };
        // How grey it is, 0 to 1: fill, label, chevron and the quiet field's strength go to
        // their disabled looks over 167 ms on decelerate, both ways, as a button's do.
        let grey: f32 = transition(
            ElementId::from((id.clone(), "greyed")),
            if self.disabled { 1.0_f32 } else { 0.0 },
            Transition::new(FAST).easing(decelerate()),
            window,
            cx,
        )
        .clamp(0.0, 1.0);
        let (rest, lit, pressed) = if quiet && !lifted {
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
                &id,
                "select-fill",
                if hovered { lit } else { rest },
                window,
                cx,
            )
        };
        let fill = if quiet && !lifted {
            fill
        } else {
            mix(fill, p.ctrl_disabled, grey)
        }
        .blend(p.accent.opacity(p.accent_soft.a * armed_mix));

        let label: SharedString = match &self.items {
            SelectItems::Static(items) => self
                .selected
                .and_then(|ix| items.get(ix))
                .map(|it| it.label.clone()),
            SelectItems::Lazy { label, .. } => label.clone(),
        }
        .or(self.placeholder)
        .unwrap_or_default();
        let label_live = if p.high_contrast && (hovered || is_pressed) {
            p.on_accent
        } else if is_pressed {
            p.text_secondary
        } else if armed {
            p.accent_text
        } else {
            p.text
        };
        let label_colour = mix(label_live, p.text_disabled, grey);
        // The quiet field hugs its label; a new label's width is reached over 250 ms.
        // Cache the DirectWrite measurement per `(label, armed, scale_factor)` on `slot`.
        let width = if quiet {
            let scale_bits = window.scale_factor().to_bits();
            let measured = match &slot.read(cx).quiet_width {
                Some((cached_label, cached_armed, cached_scale, w))
                    if *cached_label == label
                        && *cached_armed == armed
                        && *cached_scale == scale_bits =>
                {
                    *w
                }
                _ => {
                    let weight = if armed {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    };
                    let w = text_width(&label, 14.0, weight, window);
                    let cached_label = label.clone();
                    slot.update(cx, |s, _| {
                        s.quiet_width = Some((cached_label, armed, scale_bits, w));
                    });
                    w
                }
            };
            let natural = QUIET_CHROME + measured;
            transition(
                ElementId::from((id.clone(), "hug")),
                natural,
                Transition::new(NORMAL).easing(decelerate()),
                window,
                cx,
            )
        } else {
            self.width
        };

        let list_selector = shown.then(|| self.selector.clone()).flatten();
        let selected_ix = self.selected;
        let slot_hover = slot.clone();
        let slot_click = slot.clone();
        let slot_up = slot.clone();
        let slot_out = slot.clone();
        let slot_key = slot.clone();
        let slot_a11y_click = slot.clone();
        let slot_a11y_expand = slot.clone();
        let slot_a11y_collapse = slot.clone();
        let disabled = self.disabled;
        let tnum = self.tnum;
        // The raised look's lines fade with the grey.
        let raised = 1.0 - grey;
        let show_std_bevel = (!quiet || lifted) && raised > 0.0 && !is_pressed;
        let chevron_y = chevron_dip(&id, is_pressed, window, cx);
        let edge = p.accent_edge.opacity(armed_mix);
        let lifted_border = if armed_mix > 0.0 {
            p.ctrl_stroke.blend(edge)
        } else {
            p.ctrl_stroke
        };
        let trigger = div()
            .id(id.clone())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .w(px(width))
            .h(px(FIELD_H))
            .rounded(px(RADIUS_CONTROL))
            .bg(fill)
            .map(|this| {
                if quiet && lifted {
                    // Account for the 1 px border on each side so outer spacing stays 10 / 9 DIPs
                    // (`QUIET_CHROME`) while giving standard WinUI 3 lifted button chrome.
                    this.gap(px(8.0))
                        .pl(px(9.0))
                        .pr(px(8.0))
                        .border_1()
                        .border_color(lifted_border)
                        .when(show_std_bevel, |this| {
                            this.shadow(faded_lines(control_bevel(&p), raised))
                        })
                } else if quiet {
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
                                    .border_color(edge),
                            )
                        })
                } else {
                    this.gap(px(9.0))
                        .pl(px(10.0))
                        .pr(px(10.0))
                        .border_1()
                        .border_color(p.ctrl_stroke)
                        .when(show_std_bevel, |this| {
                            this.shadow(faded_lines(control_bevel(&p), raised))
                        })
                }
            })
            .role(Role::ComboBox)
            .aria_label(self.name)
            .aria_value(label.clone())
            .aria_expanded(open)
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            })
            .when(!disabled, |this| {
                this.cursor_pointer()
                    .track_focus(&trigger_focus)
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        let was_open = slot_a11y_click.read(cx).open;
                        slot_a11y_click.update(cx, |s, cx| {
                            if was_open {
                                s.close();
                            } else {
                                s.open_with(Some(selected_ix.unwrap_or(0)), window, cx);
                            }
                        });
                        window.refresh();
                    })
                    .on_a11y_action(AccessibleAction::Expand, move |_, window, cx| {
                        if !slot_a11y_expand.read(cx).open {
                            slot_a11y_expand.update(cx, |s, cx| {
                                s.open_with(Some(selected_ix.unwrap_or(0)), window, cx);
                            });
                            window.refresh();
                        }
                    })
                    .on_a11y_action(AccessibleAction::Collapse, move |_, window, cx| {
                        if slot_a11y_collapse.read(cx).open {
                            slot_a11y_collapse.update(cx, |s, _| s.close());
                            window.refresh();
                        }
                    })
                    .on_hover(move |over, window, cx| {
                        if slot_hover.read(cx).trigger_hovered != *over {
                            slot_hover.update(cx, |s, _| s.trigger_hovered = *over);
                            window.refresh();
                        }
                    })
                    .active(move |s| s.bg(pressed).shadow(Vec::new()))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        slot_click.update(cx, |s, cx| {
                            s.trigger_pressed = true;
                            s.click_trigger(open, Some(selected_ix.unwrap_or(0)), window, cx);
                        });
                        window.refresh();
                    })
                    .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                        if slot_up.read(cx).trigger_pressed {
                            slot_up.update(cx, |s, _| s.trigger_pressed = false);
                            window.refresh();
                        }
                    })
                    .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
                        if slot_out.read(cx).trigger_pressed {
                            slot_out.update(cx, |s, _| s.trigger_pressed = false);
                            window.refresh();
                        }
                    })
                    .on_key_down(move |e: &KeyDownEvent, window, cx| {
                        if matches!(e.keystroke.key.as_str(), "enter" | "space" | "down" | "up") {
                            cx.stop_propagation();
                            slot_key.update(cx, |s, cx| {
                                s.open_with(Some(selected_ix.unwrap_or(0)), window, cx)
                            });
                            window.refresh();
                        }
                    })
            })
            .when(quiet && !lifted && grey > 0.0, |this| {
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
                    .when(tnum, |this| this.tnum())
                    .when(armed, |this| this.font_weight(FontWeight::SEMIBOLD))
                    .text_color(label_colour)
                    .child(label),
            )
            .child(
                glyph(glyph::CHEVRON_DOWN, if quiet { 10.0 } else { 12.0 })
                    .relative()
                    .top(px(chevron_y))
                    .when(quiet, |this| this.ml(px(2.0)))
                    .text_color(mix(
                        if p.high_contrast && (hovered || is_pressed) {
                            p.on_accent
                        } else {
                            p.text_secondary
                        },
                        p.text_disabled,
                        grey,
                    )),
            )
            .when(show_ring, |this| this.child(focus_ring(RADIUS_CONTROL, &p)))
            .a11y_disabled(disabled);

        let items_source = self.items;
        let popup = shown
            .then(|| {
                let b = slot.read(cx).trigger_bounds.get();
                let chosen = selected_ix.unwrap_or(0);
                let list_w = f32::from(b.size.width).max(m::LIST_MIN_WIDTH);
                let built_items = match items_source {
                    SelectItems::Static(items) => items,
                    SelectItems::Lazy { build, .. } => build(cx),
                };
                let entries: Vec<MenuEntry> = built_items
                    .into_iter()
                    .enumerate()
                    .map(|(ix, mut it)| {
                        it.selected = selected_ix == Some(ix);
                        MenuEntry::Item(it)
                    })
                    .collect();
                let (tops, _) = measure_entries(&entries, metrics);
                // The chosen row lies over the field, centred vertically over the 32 px trigger.
                let row_top = visible_top(tops.get(chosen).copied().unwrap_or_default(), metrics);
                let anchor_y =
                    b.origin.y - px(metrics.pad_y() + row_top + (metrics.row_h() - FIELD_H) / 2.0);
                let anchor_x = match self.anchor {
                    Anchor::TopRight | Anchor::BottomRight => b.right(),
                    _ => b.origin.x,
                };
                let anchor_pos = point(anchor_x, anchor_y);
                render_surface(
                    &id,
                    &slot,
                    entries,
                    list_w,
                    Opening::List { chosen },
                    metrics,
                    tnum,
                    window,
                    cx,
                )
                .map(|surface| {
                    deferred(
                        anchored()
                            .anchor(self.anchor)
                            .position(anchor_pos)
                            // A field at the window's very top (Home's delay, 4 DIPs down) may
                            // put its list at the top edge, so no sliver of it shows above.
                            .snap_to_window_with_margin(Edges {
                                top: px(0.0),
                                right: px(8.0),
                                bottom: px(8.0),
                                left: px(8.0),
                            })
                            .child(
                                div()
                                    .when_some(list_selector, |this, s| {
                                        this.debug_selector(move || s.format_with("-list"))
                                    })
                                    .child(surface),
                            ),
                    )
                    .with_priority(1)
                })
            })
            .flatten();

        div()
            .relative()
            .flex_none()
            .child(trigger)
            // Track the trigger's outer border box (outside `border_1()`) so the open list aligns
            // flush over bordered and borderless triggers alike.
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_cell.set(bounds);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .when_some(popup, |this, p| this.child(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::draw;

    fn item() -> MenuEntry {
        MenuEntry::Item(MenuItem::new("x"))
    }

    /// The overlay's geometry: rows 36 high and 2 apart, a separator 4 + 1 + 4 with no row
    /// gap beside it (as the tray's).
    #[test]
    fn rows_and_separators_take_the_overlays_spacing() {
        let (tops, h) = measure_entries(
            &[item(), item(), MenuEntry::Separator, item()],
            MenuMetrics::Facet,
        );
        assert_eq!(tops, [0.0, 38.0, 83.0]);
        assert_eq!(h, 119.0);
    }

    /// Settings ComboBox drop-down geometry: 32 px rows, 4 px gap (36 px stride).
    #[test]
    fn settings_combo_rows_take_winui_metrics() {
        let (tops, h) = measure_entries(&[item(), item(), item()], MenuMetrics::SettingsCombo);
        assert_eq!(tops, [0.0, 36.0, 72.0]);
        assert_eq!(h, 104.0);
    }

    /// A list's reveal clips only while it runs, never once the list is open,
    /// and a long list's band ends where the list does, not past it.
    #[test]
    fn a_revealed_list_is_not_clipped() {
        assert_eq!(reveal_band(1.0, 4.0, 150.0, MenuMetrics::Facet), None);
        let (top, bottom) = reveal_band(0.0, 42.0, 150.0, MenuMetrics::Facet).unwrap_or_default();
        assert_eq!((top, bottom), (42.0, 78.0));
        let (_, bottom) = reveal_band(0.99, 4.0, 1000.0, MenuMetrics::Facet).unwrap_or_default();
        assert!(bottom <= MAX_LIST_H + 2.0 * m::PAD, "{bottom}");

        assert_eq!(
            reveal_band(1.0, 4.0, 150.0, MenuMetrics::SettingsCombo),
            None
        );
        let (top, bottom) =
            reveal_band(0.0, 40.0, 104.0, MenuMetrics::SettingsCombo).unwrap_or_default();
        assert_eq!((top, bottom), (40.0, 72.0));
    }

    #[test]
    fn keys_skip_disabled_rows_and_wrap() {
        let disabled = [false, true, false];
        assert_eq!(step_enabled(&disabled, Some(0), true), Some(2));
        assert_eq!(step_enabled(&disabled, Some(2), true), Some(0));
        assert_eq!(step_enabled(&disabled, None, false), Some(2));
        assert_eq!(step_enabled(&[true], None, true), None);
    }

    struct ScrollSelectHost {
        selected: usize,
        picks: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl gpui::Render for ScrollSelectHost {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let entity = cx.entity();
            let picks = Rc::clone(&self.picks);
            let items: Vec<MenuItem> = (0..18)
                .map(|i| {
                    let entity = entity.clone();
                    let picks = Rc::clone(&picks);
                    let mut item = MenuItem::new(format!("Option {i}"));
                    if i == 17 {
                        item = item.test_selector("last-option");
                    }
                    item.on_select(move |_, cx| {
                        picks.set(picks.get() + 1);
                        entity.update(cx, |this, cx| {
                            this.selected = i;
                            cx.notify();
                        });
                    })
                })
                .collect();
            div().p_4().size_full().child(
                FacetSelect::new("scroll-combo", "Scrollable combo")
                    .selected(Some(self.selected))
                    .items(items)
                    .test_selector("scroll-combo"),
            )
        }
    }

    #[gpui::test]
    fn keyboard_and_pointer_reveal_the_chosen_option(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (_, cx) = cx.add_window_view(|_, _| ScrollSelectHost {
            selected: 0,
            picks: Rc::default(),
        });
        draw(cx);
        let field = cx.debug_bounds("scroll-combo").expect("field");
        cx.simulate_click(field.center(), gpui::Modifiers::default());
        draw(cx);
        let list = cx.debug_bounds("scroll-combo-list").expect("list");
        let last = |cx: &mut gpui::VisualTestContext| cx.debug_bounds("last-option").expect("last");
        assert!(last(cx).bottom() > list.bottom());
        for key in ["end", "home", "up"] {
            cx.simulate_keystrokes(key);
            draw(cx);
            draw(cx);
            assert_eq!(
                last(cx).bottom() < list.bottom(),
                key != "home",
                "{key}: {:?} in {list:?}",
                last(cx)
            );
        }
        cx.simulate_keystrokes("enter");
        draw(cx);
        cx.simulate_click(field.center(), gpui::Modifiers::default());
        draw(cx);
        let list = cx.debug_bounds("scroll-combo-list").expect("reopened");
        assert!(last(cx).bottom() < list.bottom(), "selected row on reopen");
    }

    /// Clicking the overlay scrollbar on a scrollable Settings `FacetSelect` must NOT bleed
    /// through to the underlying menu row and must NOT trigger `on_mouse_down_out` to close it.
    #[gpui::test]
    fn scrollable_combo_scrollbar_click_does_not_pick_row_or_close(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;
        cx.update(|cx| cx.set_reduce_motion(true));
        let picks = Rc::new(std::cell::Cell::new(0));
        let picks_for_host = Rc::clone(&picks);
        let (_, cx) = cx.add_window_view(move |_, _| ScrollSelectHost {
            selected: 0,
            picks: picks_for_host,
        });
        draw(cx);
        let trigger = cx
            .debug_bounds("scroll-combo")
            .unwrap_or_else(|| panic!("combo rendered"));
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);
        let list = cx
            .debug_bounds("scroll-combo-list")
            .unwrap_or_else(|| panic!("combo list opened"));
        // Click inside the right-hand 12 px scrollbar strip (4 px inside the right edge).
        let bar_pt = point(list.right() - px(4.0), list.top() + px(80.0));
        cx.simulate_click(bar_pt, Modifiers::default());
        draw(cx);
        assert_eq!(
            picks.get(),
            0,
            "scrollbar click must not bleed through to pick a dropdown row"
        );
        assert!(
            cx.debug_bounds("scroll-combo-list").is_some(),
            "scrollbar click must not trigger on_mouse_down_out to close the dropdown"
        );
    }

    /// Frame `n` at `hz` after `start`.
    fn frame(start: Instant, hz: u32, n: u32) -> Instant {
        start + Duration::from_secs_f64(f64::from(n) / f64::from(hz))
    }

    fn assert_same(a: MenuPose, b: MenuPose, what: &str) {
        assert!(
            (a.alpha - b.alpha).abs() < 1e-3,
            "{what}: alpha {a:?} -> {b:?}"
        );
        assert!(
            (a.slide - b.slide).abs() * m::SLIDE < 0.01,
            "{what}: slide {a:?} -> {b:?}"
        );
        assert!(
            (a.reveal - b.reveal).abs() < 1e-3,
            "{what}: reveal {a:?} -> {b:?}"
        );
    }

    /// A menu closed half-way through opening, and opened again half-way through closing,
    /// goes on from what is on the screen in every part, at 60 and 240 Hz: no jump at the
    /// turn, a closing list never uncovers a row and stays in place, and a command menu
    /// slides back towards its button.
    #[test]
    fn a_menu_turned_half_way_goes_on_from_where_it_is() {
        for opening in [Opening::Command, Opening::List { chosen: 2 }] {
            for hz in [60_u32, 240] {
                for turn_at in [1_u32, 4, 10, 20].map(|f| f * hz / 240) {
                    let start = Instant::now();
                    let mut menu = MenuMotion::GONE;
                    menu.set(true, opening, false, start);
                    let at_turn = frame(start, hz, turn_at.max(1));
                    let before = menu.pose(at_turn);
                    menu.set(false, opening, false, at_turn);
                    assert_same(before, menu.pose(at_turn), "closing");
                    let mut last = before;
                    for n in 1..=hz / 4 {
                        let pose = menu.pose(frame(at_turn, hz, n));
                        assert!(pose.alpha <= last.alpha, "{opening:?} fades: {pose:?}");
                        assert!(
                            pose.reveal <= last.reveal + 1e-6,
                            "no row uncovered: {pose:?}"
                        );
                        match opening {
                            Opening::Command => assert!(pose.slide >= last.slide, "back: {pose:?}"),
                            Opening::List { .. } => assert_eq!(pose.slide, before.slide, "stays"),
                        }
                        last = pose;
                    }
                    assert!(menu.gone(frame(at_turn, hz, hz / 4)), "{opening:?} gone");

                    // Opened again half-way through its leave.
                    let mut menu = MenuMotion::GONE;
                    menu.set(true, opening, false, start);
                    menu.set(false, opening, false, at_turn);
                    let again = frame(at_turn, hz, (hz / 24).max(1));
                    let before = menu.pose(again);
                    menu.set(true, opening, false, again);
                    assert_same(before, menu.pose(again), "opening again");
                    let end = frame(again, hz, hz / 4);
                    assert_eq!(
                        menu.pose(end),
                        MenuMotion::OPEN.pose(end),
                        "{opening:?} lands"
                    );
                    assert!(!menu.running(end));
                }
            }
        }
    }

    /// A command menu leaves as the renderer's flyouts do, frame by frame at 60 and 240 Hz:
    /// opacity evenly over 83 ms, the 8 DIP slide back on the accelerate curve over 167 (under
    /// 20 % of the way once faded out, when it is gone); and it comes in fading evenly over 83
    /// ms too. A list, which closes where it is, keeps its even 167 ms.
    #[test]
    fn a_command_menu_leaves_like_the_renderer_s_flyouts() {
        for hz in [60_u32, 240] {
            let start = Instant::now();
            let mut menu = MenuMotion::OPEN;
            menu.set(false, Opening::Command, false, start);
            for n in 0..=hz / 6 {
                let at = frame(start, hz, n);
                let t = (at - start).as_secs_f32() / FAST.as_secs_f32();
                let faded = ((at - start).as_secs_f32() / 0.083).min(1.0);
                let pose = menu.pose(at);
                assert!(
                    (pose.alpha - (1.0 - faded)).abs() < 1e-3,
                    "{hz} Hz {n}: {pose:?}"
                );
                assert!(
                    (pose.slide - accelerate().sample(t)).abs() < 1e-3,
                    "{hz} Hz {n}: {pose:?}"
                );
            }
            let half = menu.pose(start + MOVING_FADE / 2);
            assert!(
                (half.alpha - 0.5).abs() < 1e-3 && half.slide < 0.2,
                "{half:?}"
            );
            assert!(!menu.gone(start + MOVING_FADE - Duration::from_millis(1)));
            assert!(menu.gone(start + MOVING_FADE));
            let mut menu = MenuMotion::GONE;
            menu.set(true, Opening::Command, false, start);
            let mut list = MenuMotion::OPEN;
            list.set(false, Opening::List { chosen: 0 }, false, start);
            for n in 0..=hz / 5 {
                let at = frame(start, hz, n);
                let t = (at - start).as_secs_f32();
                let (alpha, left) = (menu.pose(at).alpha, list.pose(at).alpha);
                assert!(
                    (alpha - (t / 0.083).min(1.0)).abs() < 1e-3,
                    "{hz} Hz in {n}"
                );
                assert!(
                    (left - (1.0 - t / 0.167).max(0.0)).abs() < 1e-3,
                    "list {n}: {left}"
                );
            }
        }
    }

    /// "Animation effects" turned off while a list unrolls: it is open at once, whole, and
    /// asks for no more frames; turned on again, nothing replays.
    #[gpui::test]
    fn a_menu_lands_at_once_when_animation_effects_go_off(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;
        cx.update(|cx| cx.set_reduce_motion(false));
        let (_host, cx) = cx.add_window_view(|_, _| RevealHost);
        draw(cx);
        let trigger = cx
            .debug_bounds("reveal-combo")
            .unwrap_or_else(|| panic!("reveal-combo rendered"));
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);
        cx.executor().advance_clock(Duration::from_millis(17));
        draw(cx);
        let band = |cx: &mut gpui::VisualTestContext| {
            f32::from(
                cx.debug_bounds("reveal-combo-list")
                    .unwrap_or_else(|| panic!("list shown"))
                    .size
                    .height,
            )
        };
        let unrolling = band(cx);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        draw(cx);
        let whole = band(cx);
        assert!(whole > unrolling, "whole at once: {unrolling} -> {whole}");
        // The frames asked for while it moved run, then it is drawn at rest and asks for none.
        let _ = cx.update(|window, cx| window.simulate_next_frame(cx));
        draw(cx);
        assert_eq!(band(cx), whole);
        assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
        cx.update(|_, cx| cx.set_reduce_motion(false));
        draw(cx);
        assert_eq!(band(cx), whole, "nothing replays");
        assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
    }

    struct RevealHost;

    impl gpui::Render for RevealHost {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div().p(px(200.0)).size_full().child(
                FacetSelect::new("reveal-combo", "Reveal combo")
                    .selected(Some(2))
                    .items(
                        ["One", "Two", "Three", "Four", "Five"]
                            .into_iter()
                            .map(MenuItem::new)
                            .collect(),
                    )
                    .test_selector("reveal-combo"),
            )
        }
    }

    /// A list closed while it is still being revealed fades out over the band it had
    /// uncovered: the rows the reveal had not reached yet never show.
    #[gpui::test]
    fn a_list_closed_mid_reveal_uncovers_no_row(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;
        cx.update(|cx| cx.set_reduce_motion(false));
        let (_host, cx) = cx.add_window_view(|_, _| RevealHost);
        draw(cx);
        let trigger = cx
            .debug_bounds("reveal-combo")
            .unwrap_or_else(|| panic!("reveal-combo rendered"));
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);
        cx.executor().advance_clock(Duration::from_millis(17));
        draw(cx);
        let band = |cx: &mut gpui::VisualTestContext| {
            f32::from(
                cx.debug_bounds("reveal-combo-list")
                    .unwrap_or_else(|| panic!("list shown"))
                    .size
                    .height,
            )
        };
        let opening = band(cx);
        cx.simulate_keystrokes("escape");
        draw(cx);
        let closing = band(cx);
        assert!(
            (closing - opening).abs() < 0.01,
            "the band stays as it was: {opening} -> {closing}"
        );
        cx.executor().advance_clock(Duration::from_millis(83));
        draw(cx);
        let later = band(cx);
        assert!(
            (later - opening).abs() < 0.01,
            "half-way through the fade: {opening} -> {later}"
        );
        cx.executor().advance_clock(Duration::from_millis(100));
        let _ = cx.update(|window, cx| window.simulate_next_frame(cx));
        draw(cx);
        assert!(cx.debug_bounds("reveal-combo-list").is_none(), "gone");
        assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
    }

    struct SelectStateHost {
        disabled: bool,
    }

    impl gpui::Render for SelectStateHost {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div().p_4().size_full().child(
                FacetSelect::new("slot-combo", "Consolidated slot combo")
                    .selected(Some(0))
                    .disabled(self.disabled)
                    .items(vec![MenuItem::new("First"), MenuItem::new("Second")])
                    .test_selector("slot-combo"),
            )
        }
    }

    /// `FacetSelect` stores trigger hover and press state on `PopupSlot`, stays idle at rest,
    /// opens on press, and clears trigger state cleanly when disabled.
    #[gpui::test]
    fn facet_select_consolidated_popup_slot_hover_press_and_disable(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, cx) = cx.add_window_view(|_, _| SelectStateHost { disabled: false });
        let host_entity = Some(host);
        draw(cx);
        assert_eq!(
            cx.update(|window, cx| window.simulate_next_frame(cx)),
            0,
            "settled FacetSelect requests zero idle frames"
        );
        let trigger = cx
            .debug_bounds("slot-combo")
            .unwrap_or_else(|| panic!("slot-combo rendered"));
        cx.simulate_mouse_move(trigger.center(), None, Modifiers::none());
        draw(cx);
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);
        assert!(
            cx.debug_bounds("slot-combo-list").is_some(),
            "click opens consolidated-slot FacetSelect"
        );
        if let Some(host) = host_entity {
            cx.update(|_, cx| {
                host.update(cx, |h, cx| {
                    h.disabled = true;
                    cx.notify();
                });
            });
            draw(cx);
        }
        assert_eq!(
            cx.update(|window, cx| window.simulate_next_frame(cx)),
            0,
            "disabled FacetSelect settles with zero idle frames"
        );
    }

    struct LazySelectHost {
        builds: Rc<std::cell::Cell<usize>>,
    }

    impl gpui::Render for LazySelectHost {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let builds = Rc::clone(&self.builds);
            div().p_4().size_full().child(
                FacetSelect::new("lazy-combo", "Lazy combo")
                    .selected(Some(0))
                    .lazy_items(Some(SharedString::new_static("First")), move |_| {
                        builds.set(builds.get() + 1);
                        vec![MenuItem::new("First"), MenuItem::new("Second")]
                    })
                    .test_selector("lazy-combo"),
            )
        }
    }

    /// `FacetSelect::lazy_items` never invokes its item builder while the drop-down is closed,
    /// and invokes it once the drop-down opens.
    #[gpui::test]
    fn facet_select_lazy_items_skips_builder_while_closed(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;
        cx.update(|cx| cx.set_reduce_motion(true));
        let builds = Rc::new(std::cell::Cell::new(0));
        let host_builds = Rc::clone(&builds);
        let (_, cx) = cx.add_window_view(|_, _| LazySelectHost {
            builds: host_builds,
        });
        draw(cx);
        draw(cx);
        assert_eq!(
            builds.get(),
            0,
            "closed FacetSelect::lazy_items must not build menu items"
        );
        let trigger = cx
            .debug_bounds("lazy-combo")
            .unwrap_or_else(|| panic!("lazy-combo rendered"));
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);
        assert!(
            builds.get() >= 1,
            "opening FacetSelect::lazy_items builds its menu items"
        );
        assert!(cx.debug_bounds("lazy-combo-list").is_some());
    }

    #[gpui::test]
    #[allow(clippy::expect_used)]
    fn a11y_menu_rows_expose_toggled_disabled_shortcuts_and_hc_bar(cx: &mut gpui::TestAppContext) {
        use crate::theme::Palette;
        use crate::widgets::a11y::{capture_in_render, inspect_node, windows_contrast_themes};
        use gpui::{AppContext as _, Toggled};

        let (switch_node, disabled_node, shortcut_node) = capture_in_render(cx, |window, cx| {
            let slot = cx.new(|cx| PopupSlot::new(cx));
            let id = ElementId::from("test-menu");
            let p = palette(cx);
            let sw = render_row(
                &id,
                &slot,
                Row {
                    item: MenuItem::new("Shortcuts").switch(true),
                    ix: 0,
                    count: 3,
                    gap_above: false,
                    listbox: false,
                    leaving: false,
                    hovered: false,
                    focused: false,
                    active_descendant: false,
                },
                MenuMetrics::Facet,
                &p,
                window,
                cx,
            );
            let dis = render_row(
                &id,
                &slot,
                Row {
                    item: MenuItem::new("Pin from clipboard").disabled(true),
                    ix: 1,
                    count: 3,
                    gap_above: true,
                    listbox: false,
                    leaving: false,
                    hovered: false,
                    focused: false,
                    active_descendant: false,
                },
                MenuMetrics::Facet,
                &p,
                window,
                cx,
            );
            let key = render_row(
                &id,
                &slot,
                Row {
                    item: MenuItem::new("Open a picture")
                        .keys(vec!["Ctrl".into(), "O".into()], false),
                    ix: 2,
                    count: 3,
                    gap_above: true,
                    listbox: false,
                    leaving: false,
                    hovered: false,
                    focused: false,
                    active_descendant: false,
                },
                MenuMetrics::Facet,
                &p,
                window,
                cx,
            );
            (inspect_node(&sw), inspect_node(&dis), inspect_node(&key))
        });

        let sw = switch_node.expect("switch row node");
        assert_eq!(sw.role(), Role::MenuItemCheckBox);
        assert_eq!(
            sw.toggled(),
            Some(Toggled::True),
            "switch row must expose toggled state for UIA TogglePattern"
        );

        let dis = disabled_node.expect("disabled row node");
        assert!(dis.is_disabled(), "disabled menu row must report disabled");

        let key = shortcut_node.expect("shortcut row node");
        assert_eq!(
            key.keyboard_shortcut(),
            Some("Ctrl+O"),
            "menu row with keycaps must expose keyboard_shortcut"
        );

        for (name, hc) in windows_contrast_themes() {
            let p = Palette::high_contrast(&hc);
            let mut bar = accent_bar(&p, MenuMetrics::SettingsCombo, true);
            assert_ne!(
                bar.style().background,
                Some(gpui::Fill::Color(p.subtle_hover.into())),
                "{name}: High Contrast SettingsCombo accent bar must not match selected fill (1:1)"
            );
        }
    }

    #[gpui::test]
    #[allow(clippy::expect_used)]
    fn a11y_disabling_open_select_closes_popup(cx: &mut gpui::TestAppContext) {
        use gpui::Modifiers;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, cx) = cx.add_window_view(|_, _| SelectStateHost { disabled: false });
        draw(cx);
        let trigger = cx.debug_bounds("slot-combo").expect("slot-combo rendered");
        cx.simulate_click(trigger.center(), Modifiers::default());
        draw(cx);
        assert!(cx.debug_bounds("slot-combo-list").is_some(), "opened");
        host.update(cx, |h, cx| {
            h.disabled = true;
            cx.notify();
        });
        draw(cx);
        assert!(
            cx.debug_bounds("slot-combo-list").is_none(),
            "disabling an open FacetSelect must close its popup"
        );
    }
}
