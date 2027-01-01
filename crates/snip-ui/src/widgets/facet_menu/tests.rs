use super::*;
use crate::widgets::draw;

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
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let picks = Rc::clone(&self.picks);
        let build = move |_: &App| {
            (0..18)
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
                .collect()
        };
        div().p_4().size_full().child(
            FacetSelect::new("scroll-combo", "Scrollable combo")
                .selected(Some(self.selected))
                .lazy_items(Some(format!("Option {}", self.selected)), build)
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

#[gpui::test]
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
                item: MenuItem::new("Open a picture").keys(vec!["Ctrl".into(), "O".into()], false),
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
