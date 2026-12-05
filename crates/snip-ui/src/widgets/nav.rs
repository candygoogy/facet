//! The navigation of a window with pages, as Windows 11 Settings draws it on the Mica: a
//! colour tile and the page's name per item, the chosen one on a soft fill with the accent's
//! pill at its left (the pill is the list's, so it can slide: [`NavPill`]).

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, BoxShadow, ClickEvent, ElementId, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_base::transition;

use crate::theme::{TypeRamp as _, palette};
use crate::widgets::controls::{focus_ring, shows_focus};
use crate::widgets::icon::{NavTile, Tile};
use crate::widgets::motion::{faded, hover_state, set_hover};

/// An item's height.
pub const NAV_ITEM_HEIGHT: f32 = 40.0;
/// The space between items.
pub const NAV_ITEM_GAP: f32 = 2.0;
/// The pill's height, centred on its item.
const PILL_HEIGHT: f32 = 16.0;

/// What choosing an item does.
type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// One page in the navigation.
#[derive(IntoElement)]
pub struct NavItem {
    id: ElementId,
    tile: Tile,
    label: SharedString,
    selected: bool,
    focus: FocusHandle,
    selector: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl NavItem {
    /// The item for `label`, its tile `tile`, focused through `focus` (kept by the window, so
    /// the arrow keys can move between items).
    pub fn new(
        id: impl Into<ElementId>,
        tile: Tile,
        label: impl Into<SharedString>,
        focus: &FocusHandle,
    ) -> NavItem {
        NavItem {
            id: id.into(),
            tile,
            label: label.into(),
            selected: false,
            focus: focus.clone(),
            selector: None,
            on_click: None,
        }
    }

    /// The page shown.
    pub fn selected(mut self, selected: bool) -> NavItem {
        self.selected = selected;
        self
    }

    /// Found by tests under `selector`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> NavItem {
        self.selector = Some(selector.into());
        self
    }

    /// What a click (or Space or Enter) does.
    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> NavItem {
        self.on_click = Some(Rc::new(f));
        self
    }
}

impl RenderOnce for NavItem {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let show_ring = shows_focus(&self.focus, window);
        let selected = self.selected;
        // The fill fades to the chosen one's, or the hover's, and back; a press shows at once.
        let hover = hover_state(&self.id, window, cx);
        let hovered = *hover.read(cx);
        let fill = faded(
            &self.id,
            "nav-fill",
            if selected {
                p.nav_on
            } else if hovered {
                p.subtle_hover
            } else {
                p.subtle_hover.opacity(0.0)
            },
            window,
            cx,
        );
        div()
            .id(self.id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.0))
            .h(px(NAV_ITEM_HEIGHT))
            .px(px(10.0))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .cursor_pointer()
            .role(Role::Tab)
            .aria_label(self.label.clone())
            .bg(fill)
            .when(selected, |this| {
                this.border_1().border_color(p.card_stroke).shadow(vec![
                    BoxShadow::new(px(0.0), px(1.0), p.card_hi).inset(),
                    BoxShadow::new(
                        px(0.0),
                        px(1.0),
                        gpui::Hsla::black().opacity(if p.dark { 0.25 } else { 0.045 }),
                    )
                    .blur_radius(px(3.0)),
                ])
            })
            .on_hover(set_hover(hover))
            .when(!selected, |this| this.active(|s| s.bg(p.subtle_pressed)))
            .track_focus(&self.focus.clone().tab_stop(true))
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.to_string())
            })
            .when_some(self.on_click, |this, f| {
                this.on_click(move |e, window, cx| f(e, window, cx))
            })
            .child(NavTile::new(self.tile, 24.0))
            .child(
                div()
                    .type_body()
                    .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                    .text_color(p.text)
                    .truncate()
                    .child(self.label),
            )
            .when(show_ring, |this| this.child(focus_ring(7.0, &p)))
    }
}

/// The accent's pill beside the chosen item: it glides from the last item chosen to the new
/// one, as Windows' navigation does.
#[derive(IntoElement)]
pub struct NavPill {
    index: usize,
}

impl NavPill {
    /// The pill beside item `index` (from 0). Put it in the list's `relative` container,
    /// whose items start at its top.
    pub fn new(index: usize) -> NavPill {
        NavPill { index }
    }
}

/// The pill's travel: the motion table's 250 ms on decelerate.
const PILL: std::time::Duration = crate::widgets::motion::REVEAL;

impl RenderOnce for NavPill {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        #[allow(clippy::cast_precision_loss)]
        let target = self.index as f32 * (NAV_ITEM_HEIGHT + NAV_ITEM_GAP)
            + (NAV_ITEM_HEIGHT - PILL_HEIGHT) / 2.0;
        let top: f32 = transition(
            ElementId::from("nav-pill-lead"),
            target,
            crate::widgets::motion::glide(PILL),
            window,
            cx,
        );
        let bottom = top + PILL_HEIGHT;
        div()
            .absolute()
            .left(px(0.0))
            .top(px(top))
            .child(prism_bar(bottom - top, &p))
    }
}

/// The 3-DIP vertical prism (blue, violet, rose) marking the current page: the one place the
/// prism lives besides the app icon.
fn prism_bar(height: f32, p: &crate::theme::Palette) -> gpui::Div {
    div()
        .relative()
        .w(px(3.0))
        .h(px(height))
        .rounded(px(1.5))
        .overflow_hidden()
        .bg(gpui::linear_gradient(
            180.0,
            gpui::linear_color_stop(p.prism[0], 0.0),
            gpui::linear_color_stop(p.prism[2], 1.0),
        ))
        .child(div().absolute().inset_0().bg(gpui::linear_gradient(
            180.0,
            gpui::linear_color_stop(p.prism[1].opacity(0.0), 0.15),
            gpui::linear_color_stop(p.prism[1].opacity(0.9), 0.52),
        )))
}
