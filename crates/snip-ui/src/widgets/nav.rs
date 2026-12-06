//! The navigation of a window with pages, as Windows 11 Settings (WinUI 3 NavigationView)
//! draws it on the Mica: a Segoe Fluent glyph and the page's name per item, the chosen one
//! over a gliding selection fill ([`NavSelection`]) with Windows' 3-DIP vertical accent
//! indicator pill at its left ([`NavPill`]).

use std::rc::Rc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, ClickEvent, ElementId, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use gpui_base::transition;

use crate::theme::{TypeRamp as _, palette};
use crate::widgets::DebugSelector;
use crate::widgets::controls::{focus_ring, shows_focus};
use crate::widgets::icon::{Tile, glyph};
use crate::widgets::motion::{REVEAL, faded, hover_state, set_hover, settle};

/// An item's height.
pub const NAV_ITEM_HEIGHT: f32 = 40.0;
/// The space between items.
pub const NAV_ITEM_GAP: f32 = 2.0;
/// The pill's height, centred on its item.
const PILL_HEIGHT: f32 = 16.0;
/// The gliding selection card's travel duration (250 ms on `open`).
const PILL: Duration = REVEAL;
/// The stretching accent pill's leading end (200 ms) and trailing end (300 ms).
const PILL_LEAD: Duration = Duration::from_millis(200);
const PILL_TRAIL: Duration = Duration::from_millis(300);

/// Vertical offset of item `index` (from 0) inside the navigation list.
fn item_top(index: usize) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    {
        index as f32 * (NAV_ITEM_HEIGHT + NAV_ITEM_GAP)
    }
}

/// Durations `(top_span, bottom_span)` for the accent pill moving from `from` to `to`:
/// the leading end moves over 200 ms and the trailing end follows over 300 ms so the pill
/// stretches in the direction of travel, then settles back to [`PILL_HEIGHT`].
fn nav_bar_durations(from: usize, to: usize) -> (Duration, Duration) {
    if to > from {
        (PILL_TRAIL, PILL_LEAD)
    } else if to < from {
        (PILL_LEAD, PILL_TRAIL)
    } else {
        (PILL, PILL)
    }
}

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
    selector: Option<DebugSelector>,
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
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
    }

    /// Prefixed test selector (`<prefix><body>`), formatted lazily inside `debug_selector`.
    pub(crate) fn prefixed_selector(mut self, prefix: &'static str, body: &'static str) -> NavItem {
        self.selector = Some(DebugSelector::Prefixed(prefix, body));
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
        let focus = self.focus.tab_stop(true);
        let show_ring = shows_focus(&focus, window);
        let selected = self.selected;
        // Only unselected items fade a hover fill; the chosen item sits over `NavSelection`.
        let hover = hover_state(&self.id, window, cx);
        let hovered = *hover.read(cx);
        let fill = faded(
            &self.id,
            "nav-fill",
            if !selected && hovered {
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
            .gap(px(14.0))
            .h(px(NAV_ITEM_HEIGHT))
            .pl(px(14.0))
            .pr(px(12.0))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .cursor_pointer()
            .role(Role::Tab)
            .aria_label(self.label.clone())
            .bg(fill)
            .on_hover(set_hover(hover))
            .when(!selected, |this| this.active(|s| s.bg(p.subtle_pressed)))
            .track_focus(&focus)
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            })
            .when_some(self.on_click, |this, f| {
                this.on_click(move |e, window, cx| f(e, window, cx))
            })
            .child(glyph(self.tile.glyph(), 16.0).text_color(p.text))
            .child(
                div()
                    .type_body()
                    .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                    .text_color(p.text)
                    .truncate()
                    .child(self.label),
            )
            .when(show_ring, |this| {
                this.child(focus_ring(crate::theme::RADIUS_CONTROL, &p))
            })
    }
}

/// The gliding selection card behind the chosen navigation item: moves smoothly to the new
/// item instead of cross-fading two lit items at once.
#[derive(IntoElement)]
pub struct NavSelection {
    index: usize,
}

impl NavSelection {
    /// The selection card behind item `index` (from 0). Put it before the [`NavItem`]s inside
    /// the list's `relative` container so icons and labels sit on top of it.
    pub fn new(index: usize) -> NavSelection {
        NavSelection { index }
    }
}

impl RenderOnce for NavSelection {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let top: f32 = transition(
            ElementId::from("nav-selection-top"),
            item_top(self.index),
            settle(PILL),
            window,
            cx,
        );
        div()
            .absolute()
            .left_0()
            .top(px(top))
            .w_full()
            .h(px(NAV_ITEM_HEIGHT))
            .rounded(px(crate::theme::RADIUS_CONTROL))
            .bg(p.subtle)
    }
}

/// The accent's pill beside the chosen item: its leading end moves faster than its trailing
/// end so the pill stretches as it glides to the new item, as Windows' navigation does.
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

impl RenderOnce for NavPill {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let last_state = window.use_keyed_state(ElementId::from("nav-pill-last"), cx, |_, _| {
            (self.index, (PILL, PILL))
        });
        let (prev, prev_spans) = *last_state.read(cx);
        let (top_span, bot_span) = if prev != self.index {
            let spans = nav_bar_durations(prev, self.index);
            last_state.update(cx, |v, _| *v = (self.index, spans));
            spans
        } else {
            prev_spans
        };
        let rest_top = item_top(self.index) + (NAV_ITEM_HEIGHT - PILL_HEIGHT) / 2.0;
        let rest_bot = rest_top + PILL_HEIGHT;
        let top: f32 = transition(
            ElementId::from("nav-pill-top"),
            rest_top,
            settle(top_span),
            window,
            cx,
        );
        let bot: f32 = transition(
            ElementId::from("nav-pill-bot"),
            rest_bot,
            settle(bot_span),
            window,
            cx,
        );
        div()
            .absolute()
            .left(px(0.0))
            .top(px(top.min(bot)))
            .child(accent_pill((bot - top).abs().max(PILL_HEIGHT), &p))
    }
}

/// WinUI 3's 3-DIP vertical selection indicator pill in Windows' accent colour.
fn accent_pill(height: f32, p: &crate::theme::Palette) -> gpui::Div {
    div().w(px(3.0)).h(px(height)).rounded(px(1.5)).bg(p.accent)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{
        AppContext as _, Context, FocusHandle, IntoElement, Modifiers, Render, TestAppContext,
        VisualTestContext, Window, div, prelude::*, px,
    };
    use gpui_component::Root;

    use super::{
        NAV_ITEM_GAP, NavItem, NavPill, NavSelection, PILL, PILL_LEAD, PILL_TRAIL,
        nav_bar_durations,
    };
    use crate::widgets::icon::Tile;

    #[test]
    fn nav_bar_spans_leading_and_trailing_durations() {
        // Moving down: bottom leads (200 ms), top trails (300 ms).
        assert_eq!(nav_bar_durations(0, 3), (PILL_TRAIL, PILL_LEAD));
        assert_eq!(
            nav_bar_durations(1, 2),
            (Duration::from_millis(300), Duration::from_millis(200))
        );
        // Moving up: top leads (200 ms), bottom trails (300 ms).
        assert_eq!(nav_bar_durations(4, 1), (PILL_LEAD, PILL_TRAIL));
        assert_eq!(
            nav_bar_durations(2, 0),
            (Duration::from_millis(200), Duration::from_millis(300))
        );
        // Unchanged: symmetric duration.
        assert_eq!(nav_bar_durations(2, 2), (PILL, PILL));
    }

    struct NavHost {
        selected: usize,
        focus: Vec<FocusHandle>,
    }

    impl Render for NavHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let tiles = [Tile::General, Tile::Shortcuts, Tile::Screenshots];
            let labels = ["General", "Shortcuts", "Screenshots"];
            let selectors = ["nav-0", "nav-1", "nav-2"];
            div().w(px(220.0)).p_2().child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(NAV_ITEM_GAP))
                    .child(NavSelection::new(self.selected))
                    .children((0..3).map(|ix| {
                        NavItem::new(("item", ix), tiles[ix], labels[ix], &self.focus[ix])
                            .selected(ix == self.selected)
                            .test_selector(selectors[ix])
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected = ix;
                                cx.notify();
                            }))
                    }))
                    .child(NavPill::new(self.selected)),
            )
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
    fn nav_selection_and_pill_switch_down_and_up(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let mut host_entity = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|cx| NavHost {
                selected: 0,
                focus: (0..3).map(|_| cx.focus_handle()).collect(),
            });
            host_entity = Some(host.clone());
            Root::new(host, window, cx)
        });
        draw(cx);
        // Move down to item 2 by click.
        let b2 = cx
            .debug_bounds("nav-2")
            .unwrap_or_else(|| panic!("nav-2 rendered"));
        cx.simulate_click(b2.center(), Modifiers::default());
        draw(cx);
        if let Some(host) = &host_entity {
            assert_eq!(cx.read(|cx| host.read(cx).selected), 2);
        }
        // Move back up to item 0 by click.
        let b0 = cx
            .debug_bounds("nav-0")
            .unwrap_or_else(|| panic!("nav-0 rendered"));
        cx.simulate_click(b0.center(), Modifiers::default());
        draw(cx);
        if let Some(host) = &host_entity {
            assert_eq!(cx.read(|cx| host.read(cx).selected), 0);
        }
        // Rapid mid-flight reversal: move down to 2, advance partway, reverse to 1, then settle.
        cx.simulate_click(b2.center(), Modifiers::default());
        draw(cx);
        cx.executor().advance_clock(Duration::from_millis(80));
        draw(cx);
        let b1 = cx
            .debug_bounds("nav-1")
            .unwrap_or_else(|| panic!("nav-1 rendered"));
        cx.simulate_click(b1.center(), Modifiers::default());
        draw(cx);
        cx.executor().advance_clock(Duration::from_millis(400));
        draw(cx);
        if let Some(host) = &host_entity {
            assert_eq!(cx.read(|cx| host.read(cx).selected), 1);
        }
    }
}
