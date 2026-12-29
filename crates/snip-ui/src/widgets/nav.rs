//! The navigation of a window with pages, drawn on the Mica: a Segoe Fluent glyph and the
//! page's name per item, the chosen one over a gliding selection fill ([`NavSelection`]) with
//! Windows' 3×16 vertical accent indicator pill at its left ([`NavPill`], 200 ms lead /
//! 300 ms trail stretch-and-settle).

use std::rc::Rc;
use std::time::Duration;

use crate::theme::{TypeRamp as _, palette};
use crate::widgets::DebugSelector;
use crate::widgets::controls::{focus_ring, shows_focus};
use crate::widgets::icon::{Tile, glyph};
use crate::widgets::motion::{REVEAL, faded, hover_state, set_hover, settle, transition};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, ClickEvent, ElementId, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};

/// An item's height.
pub const NAV_ITEM_HEIGHT: f32 = 40.0;
/// The space between items.
pub const NAV_ITEM_GAP: f32 = 2.0;
/// The accent pill's width.
pub const PILL_WIDTH: f32 = 3.0;
/// The accent pill's resting height, centred on its item.
pub const PILL_HEIGHT: f32 = 16.0;
/// The accent pill's corner radius.
pub const PILL_RADIUS: f32 = 2.0;
/// The gliding selection card's travel duration (250 ms).
const PILL: Duration = REVEAL;
/// The stretching accent pill's leading end (200 ms).
pub const PILL_LEAD: Duration = Duration::from_millis(snip_geometry::design::motion::PILL_LEAD_MS);
/// The stretching accent pill's trailing end (300 ms).
pub const PILL_TRAIL: Duration =
    Duration::from_millis(snip_geometry::design::motion::PILL_TRAIL_MS);

/// Vertical offset of item `index` (from 0) inside the navigation list.
pub fn item_top(index: usize) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    {
        index as f32 * (NAV_ITEM_HEIGHT + NAV_ITEM_GAP)
    }
}

/// Durations `(top_span, bottom_span)` for the accent pill moving from `from` to `to`:
/// the leading end moves over 200 ms and the trailing end follows over 300 ms so the pill
/// stretches in the direction of travel, then settles back to [`PILL_HEIGHT`].
pub fn nav_bar_durations(from: usize, to: usize) -> (Duration, Duration) {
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
    position: Option<(usize, usize)>,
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
            position: None,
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

    /// 1-based position in the navigation list and total item count for screen readers.
    pub fn position(mut self, pos: usize, total: usize) -> NavItem {
        self.position = Some((pos, total));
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
        let hover = hover_state(&self.id, window, cx);
        let hovered = *hover.read(cx);
        // The chosen item sits over `NavSelection`'s `p.subtle` card; hovering it adds a subtle
        // tint lift (skipped in High Contrast where `NavSelection` is already opaque highlight).
        let rest_or_hover = match (selected, hovered) {
            (false, false) => p.subtle_hover.opacity(0.0),
            (false, true) => p.subtle_hover,
            (true, false) => p.subtle_hover.opacity(0.0),
            (true, true) => {
                if p.high_contrast {
                    p.subtle_hover.opacity(0.0)
                } else {
                    p.subtle_pressed
                }
            }
        };
        let fill = faded(&self.id, "nav-fill", rest_or_hover, window, cx);
        let pressed_fill = p.subtle_pressed;
        // In Windows High Contrast, selected/hovered/pressed items carry `COLOR_HIGHLIGHT`,
        // so foreground text and icon must switch to `COLOR_HIGHLIGHTTEXT` (`p.on_accent`).
        let highlighted = p.high_contrast && (selected || hovered);
        let fg = if highlighted { p.on_accent } else { p.text };
        let pressed_fg = if p.high_contrast {
            p.on_accent
        } else {
            p.text_secondary
        };
        let label_selector = self.selector.clone();
        let icon_selector = self.selector.clone();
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
            .aria_selected(selected)
            .when_some(self.position, |this, (pos, total)| {
                this.aria_position_in_set(pos).aria_size_of_set(total)
            })
            .text_color(fg)
            .bg(fill)
            .on_hover(set_hover(hover))
            .active(move |s| s.bg(pressed_fill).text_color(pressed_fg))
            .track_focus(&focus)
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            })
            .when_some(self.on_click, |this, f| {
                this.on_click(move |e, window, cx| f(e, window, cx))
            })
            .child(
                glyph(self.tile.glyph(), 16.0).when_some(icon_selector, |this, s| {
                    this.debug_selector(move || s.format_with(".icon"))
                }),
            )
            .child(
                div()
                    .type_body()
                    .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                    .truncate()
                    .when_some(label_selector, |this, s| {
                        this.debug_selector(move || s.format_with(".label"))
                    })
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
    selector: Option<DebugSelector>,
}

impl NavSelection {
    /// The selection card behind item `index` (from 0). Put it before the [`NavItem`]s inside
    /// the list's `relative` container so icons and labels sit on top of it.
    pub fn new(index: usize) -> NavSelection {
        NavSelection {
            index,
            selector: None,
        }
    }

    /// Found by tests under `selector`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> NavSelection {
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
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
            .when_some(self.selector, |this, s| {
                this.debug_selector(move || s.format())
            })
    }
}

/// The accent's pill beside the chosen item: its leading end moves faster (200 ms) than its
/// trailing end (300 ms) so the pill stretches as it glides to the new item.
#[derive(IntoElement)]
pub struct NavPill {
    index: usize,
    selector: Option<DebugSelector>,
}

impl NavPill {
    /// The pill beside item `index` (from 0). Put it in the list's `relative` container,
    /// whose items start at its top.
    pub fn new(index: usize) -> NavPill {
        NavPill {
            index,
            selector: None,
        }
    }

    /// Found by tests under `selector`.
    pub fn test_selector(mut self, selector: impl Into<SharedString>) -> NavPill {
        self.selector = Some(DebugSelector::Text(selector.into()));
        self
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
        div().absolute().left(px(0.0)).top(px(top.min(bot))).child(
            accent_pill((bot - top).abs().max(PILL_HEIGHT), &p)
                .when_some(self.selector, |this, s| {
                    this.debug_selector(move || s.format())
                }),
        )
    }
}

/// WinUI 3's 3-DIP vertical selection indicator pill in Windows' accent colour (switches to
/// `COLOR_HIGHLIGHTTEXT` in High Contrast so it stays visible over the `COLOR_HIGHLIGHT` row).
fn accent_pill(height: f32, p: &crate::theme::Palette) -> gpui::Div {
    div()
        .w(px(PILL_WIDTH))
        .h(px(height))
        .rounded(px(PILL_RADIUS))
        .bg(if p.high_contrast {
            p.on_accent
        } else {
            p.accent
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{
        Context, FocusHandle, IntoElement, Modifiers, Render, TestAppContext, Window, div,
        prelude::*, px,
    };

    use super::{
        NAV_ITEM_GAP, NavItem, NavPill, NavSelection, PILL_LEAD, PILL_TRAIL, item_top,
        nav_bar_durations,
    };
    use crate::widgets::draw;
    use crate::widgets::icon::Tile;

    #[test]
    fn nav_item_tops_and_pill_lead_direction() {
        assert_eq!(item_top(0), 0.0);
        assert_eq!(item_top(1), 42.0);
        assert_eq!(item_top(2), 84.0);
        // Moving down: bottom leads (200 ms), top trails (300 ms).
        assert_eq!(nav_bar_durations(0, 2), (PILL_TRAIL, PILL_LEAD));
        // Moving up: top leads (200 ms), bottom trails (300 ms).
        assert_eq!(nav_bar_durations(2, 0), (PILL_LEAD, PILL_TRAIL));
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
            div().w(px(220.0)).px(px(10.0)).child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(NAV_ITEM_GAP))
                    .child(NavSelection::new(self.selected).test_selector("nav-selection"))
                    .children((0..3).map(|ix| {
                        NavItem::new(("item", ix), tiles[ix], labels[ix], &self.focus[ix])
                            .selected(ix == self.selected)
                            .test_selector(selectors[ix])
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected = ix;
                                cx.notify();
                            }))
                    }))
                    .child(NavPill::new(self.selected).test_selector("nav-pill")),
            )
        }
    }

    #[gpui::test]
    fn nav_selection_and_pill_glide_cleanly_across_items(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(false));
        let (host, cx) = cx.add_window_view(|_, cx| NavHost {
            selected: 0,
            focus: (0..3).map(|_| cx.focus_handle()).collect(),
        });
        let host_entity = Some(host);
        draw(cx);

        let b0 = cx.debug_bounds("nav-0").unwrap_or_else(|| panic!("nav-0"));
        let b1 = cx.debug_bounds("nav-1").unwrap_or_else(|| panic!("nav-1"));
        let b2 = cx.debug_bounds("nav-2").unwrap_or_else(|| panic!("nav-2"));
        assert_eq!(f32::from(b0.size.height), 40.0);
        assert_eq!(f32::from(b1.top() - b0.top()), 42.0);
        assert_eq!(f32::from(b2.top() - b1.top()), 42.0);

        let sel0 = cx
            .debug_bounds("nav-selection")
            .unwrap_or_else(|| panic!("nav-selection"));
        assert_eq!(sel0.top(), b0.top());
        assert_eq!(f32::from(sel0.size.height), 40.0);

        let pill0 = cx
            .debug_bounds("nav-pill")
            .unwrap_or_else(|| panic!("nav-pill"));
        assert_eq!(f32::from(pill0.size.width), 3.0);
        assert_eq!(f32::from(pill0.size.height), 16.0);
        assert_eq!(f32::from(pill0.top() - b0.top()), 12.0);

        // Click item 2: selection card and 200/300 ms pill settle on item 2.
        cx.simulate_click(b2.center(), Modifiers::default());
        draw(cx);
        if let Some(host) = &host_entity {
            assert_eq!(cx.read(|cx| host.read(cx).selected), 2);
        }
        cx.executor().advance_clock(Duration::from_millis(350));
        draw(cx);
        let sel2 = cx
            .debug_bounds("nav-selection")
            .unwrap_or_else(|| panic!("settled nav-selection"));
        assert_eq!(sel2.top(), b2.top());
        let pill2 = cx
            .debug_bounds("nav-pill")
            .unwrap_or_else(|| panic!("settled pill on 2"));
        assert_eq!(f32::from(pill2.size.height), 16.0);
        assert_eq!(f32::from(pill2.top() - b2.top()), 12.0);
    }

    #[gpui::test]
    #[allow(clippy::expect_used)]
    fn a11y_nav_item_exposes_selected_state_and_hc_pill_contrasts(cx: &mut TestAppContext) {
        use crate::theme::Palette;
        use crate::widgets::a11y::{capture_in_render, inspect_node, windows_contrast_themes};

        let (sel_node, unsel_node) = capture_in_render(cx, |window, cx| {
            let f0 = cx.focus_handle();
            let f1 = cx.focus_handle();
            let a = NavItem::new("nav-a", Tile::General, "General", &f0)
                .selected(true)
                .position(1, 6)
                .render(window, cx)
                .into_element();
            let b = NavItem::new("nav-b", Tile::Shortcuts, "Shortcuts", &f1)
                .selected(false)
                .position(2, 6)
                .render(window, cx)
                .into_element();
            (inspect_node(&a), inspect_node(&b))
        });
        let sel = sel_node.expect("selected tab");
        assert_eq!(
            sel.is_selected(),
            Some(true),
            "selected NavItem must set aria_selected(true)"
        );
        assert_eq!(sel.position_in_set(), Some(1));
        assert_eq!(sel.size_of_set(), Some(6));
        let unsel = unsel_node.expect("unselected tab");
        assert_eq!(
            unsel.is_selected(),
            Some(false),
            "unselected NavItem must set aria_selected(false)"
        );
        assert_eq!(unsel.position_in_set(), Some(2));
        assert_eq!(unsel.size_of_set(), Some(6));

        for (name, hc) in windows_contrast_themes() {
            let p = Palette::high_contrast(&hc);
            let mut pill = super::accent_pill(16.0, &p);
            assert_ne!(
                pill.style().background,
                Some(gpui::Fill::Color(p.subtle.into())),
                "{name}: High Contrast NavPill must not match NavSelection fill (1:1)"
            );
        }
    }
}
