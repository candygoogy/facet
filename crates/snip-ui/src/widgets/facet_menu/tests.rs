use super::*;
use crate::widgets::draw;

#[test]
fn keys_skip_disabled_rows_and_wrap() {
    let disabled = [false, true, false];
    assert_eq!(step_enabled(disabled.into_iter(), Some(0), true), Some(2));
    assert_eq!(step_enabled(disabled.into_iter(), Some(2), true), Some(0));
    assert_eq!(step_enabled(disabled.into_iter(), None, false), Some(2));
    assert_eq!(step_enabled([true].into_iter(), None, true), None);
}

struct ScrollSelectHost {
    count: usize,
    selected: usize,
    picks: std::rc::Rc<std::cell::Cell<usize>>,
}

impl gpui::Render for ScrollSelectHost {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let picks = Rc::clone(&self.picks);
        let count = self.count;
        let build = move |_: &App| {
            (0..count)
                .map(|i| {
                    let entity = entity.clone();
                    let picks = Rc::clone(&picks);
                    let mut item = MenuItem::new(format!("Option {i}"));
                    if i == count - 2 {
                        item = item.test_selector("penultimate");
                    }
                    if i == count - 1 {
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
        count: 18,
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
        count: 18,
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
    cx.simulate_click(point(px(1.), px(1.)), Modifiers::default());
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_none());
    assert_eq!(picks.get(), 0);
}

#[gpui::test]
fn a11y_menu_rows_expose_toggled_disabled_shortcuts_and_hc_bar(cx: &mut gpui::TestAppContext) {
    use crate::theme::Palette;
    use crate::widgets::a11y::{capture_in_render, inspect_node, windows_contrast_themes};
    use gpui::{AppContext as _, Toggled};

    let (switch_node, disabled_node, shortcut_node, option_node) =
        capture_in_render(cx, |window, cx| {
            let slot = cx.new(|cx| PopupSlot::new(cx));
            let id = ElementId::from("test-menu");
            let p = palette(cx);
            let mut node = |item, ix, count, listbox| {
                let row = Row {
                    item,
                    ix,
                    count,
                    gap_above: ix > 0,
                    listbox,
                    leaving: false,
                    hovered: false,
                    focused: listbox,
                    active_descendant: listbox,
                };
                let metrics = if listbox {
                    MenuMetrics::SettingsCombo
                } else {
                    MenuMetrics::Facet
                };
                inspect_node(&render_row(&id, &slot, row, metrics, &p, window, cx))
            };
            (
                node(MenuItem::new("Shortcuts").switch(true), 0, 3, false),
                node(
                    MenuItem::new("Pin from clipboard").disabled(true),
                    1,
                    3,
                    false,
                ),
                node(
                    MenuItem::new("Open a picture").keys(vec!["Ctrl".into(), "O".into()], false),
                    2,
                    3,
                    false,
                ),
                node(MenuItem::new("Time").selected(true), 1, 14, true),
            )
        });

    let option = option_node.unwrap();
    assert_eq!(option.role(), Role::ListBoxOption);
    assert_eq!(option.position_in_set(), Some(2));
    assert_eq!(option.size_of_set(), Some(14));
    assert_eq!(option.is_selected(), Some(true));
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
fn high_contrast_menu_ink_follows_the_row_background(cx: &mut gpui::TestAppContext) {
    use crate::widgets::a11y::{capture_in_render, windows_contrast_themes};
    use gpui::AppContext as _;

    capture_in_render(cx, |window, cx| {
        let slot = cx.new(|cx| PopupSlot::new(cx));
        for (name, hc) in windows_contrast_themes() {
            let p = Palette::high_contrast(&hc);
            let id = ElementId::from(name);
            for (ix, (selected, hovered, disabled, leaving, expected)) in [
                (false, false, false, false, p.text),
                (false, true, false, false, p.on_accent),
                (true, false, false, false, p.on_accent),
                (true, true, true, false, p.text_disabled),
                (false, true, false, true, p.text),
            ]
            .into_iter()
            .enumerate()
            {
                let row = Row {
                    item: MenuItem::new("Time").selected(selected).disabled(disabled),
                    ix,
                    count: 5,
                    gap_above: ix > 0,
                    listbox: true,
                    leaving,
                    hovered,
                    focused: false,
                    active_descendant: false,
                };
                let mut el =
                    render_row(&id, &slot, row, MenuMetrics::SettingsCombo, &p, window, cx);
                assert_eq!(el.style().text.color, Some(expected), "{name} row {ix}");
            }
        }
    });
}

#[test]
fn closing_and_reopening_keep_the_visible_part_of_the_menu() {
    let now = Instant::now();
    let tick = Duration::from_millis(40);
    for list in [false, true] {
        let pose = |m: &MenuMotion, at| (m.alpha.value(at), m.position.value(at));
        let mut motion = MenuMotion::GONE;
        motion.set(true, list, false, now);
        let entering = pose(&motion, now + tick);
        motion.set(false, list, false, now + tick);
        assert_eq!(pose(&motion, now + tick), entering);
        let leaving = pose(&motion, now + tick * 2);
        assert!(leaving.0 > 0. && leaving.0 < entering.0);
        if !list {
            let travel = entering.1 + (1. - entering.1) * accelerate().sample(40. / 167.);
            assert!((leaving.1 - travel).abs() < 0.001);
            assert!(entering.1 > 0. && entering.1 < leaving.1);
            assert!((entering.0 - 40. / 83.).abs() < 0.001);
        } else {
            assert_eq!(entering.0, 1.);
            assert!((entering.1 - list_reveal().sample(40. / 204.)).abs() < 0.001);
            assert!(entering.1 > 0. && entering.1 < 1.);
            assert_eq!(entering.1, leaving.1);
        }
        motion.set(true, list, false, now + tick * 2);
        assert_eq!(pose(&motion, now + tick * 2), leaving);
        let end = pose(&motion, now + Duration::from_millis(284));
        assert_eq!(end, (1., f32::from(list)));
        motion.set(false, list, true, now + Duration::from_millis(285));
        assert!(motion.gone(now + Duration::from_millis(285)));
    }
}

#[gpui::test]
fn long_list_scrolls_to_last_choice_and_escape_returns_focus(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        crate::app::init_keyboard(cx);
        cx.set_reduce_motion(true);
    });
    let picks = Rc::new(Cell::new(0));
    let (_, cx) = cx.add_window_view(|_, _| ScrollSelectHost {
        count: 14,
        selected: 13,
        picks: picks.clone(),
    });
    draw(cx);
    let field = cx.debug_bounds("scroll-combo").unwrap();
    cx.simulate_click(field.center(), Default::default());
    draw(cx);
    let last = cx.debug_bounds("last-option").unwrap();
    let list = cx.debug_bounds("scroll-combo-list").unwrap();
    assert_eq!(last.size.height, px(32.));
    assert_eq!(
        last.top() - cx.debug_bounds("penultimate").unwrap().bottom(),
        px(4.)
    );
    assert_eq!(last.top() - list.top(), px(320.));
    assert_eq!(list.size.height, px(356.));
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_none());
    cx.simulate_keystrokes("space");
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_some());
    cx.simulate_keystrokes("ctrl-tab");
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_some());
    cx.simulate_keystrokes("shift-tab");
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_none());
    assert_eq!(picks.get(), 0);
}

#[gpui::test]
fn delay_unrolls_over_its_field_and_glides_to_the_new_width(cx: &mut gpui::TestAppContext) {
    struct Delay(bool);
    impl gpui::Render for Delay {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let labels = ["Off", "10-second delay"];
            let ix = usize::from(self.0);
            div().flex().items_start().pt(px(140.)).pl(px(250.)).child(
                FacetSelect::new("delay", "Delay")
                    .delay(ix as f32)
                    .selected(Some(ix))
                    .test_selector("delay")
                    .lazy_items(Some(labels[ix]), move |_| {
                        vec![
                            MenuItem::new(labels[0]),
                            MenuItem::new(labels[1]).test_selector("second"),
                        ]
                    }),
            )
        }
    }
    let (host, cx) = cx.add_window_view(|_, _| Delay(false));
    draw(cx);
    let field = |cx: &mut gpui::VisualTestContext| cx.debug_bounds("delay").unwrap();
    let start = field(cx).size.width;
    host.update(cx, |host, cx| {
        host.0 = true;
        cx.notify();
    });
    draw(cx);
    assert_eq!(field(cx).size.width, start);
    cx.executor().advance_clock(Duration::from_millis(80));
    draw(cx);
    let middle = field(cx).size.width;
    cx.executor().advance_clock(Duration::from_millis(170));
    draw(cx);
    let end = field(cx);
    assert!(
        start < middle && middle < end.size.width,
        "{start:?} {middle:?} {end:?}"
    );
    cx.simulate_click(end.center(), Default::default());
    draw(cx);
    let initial = cx.debug_bounds("delay-list").unwrap();
    assert_eq!(initial.size.height, px(36.));
    cx.executor().advance_clock(Duration::from_millis(40));
    draw(cx);
    let partial = cx.debug_bounds("delay-list").unwrap();
    assert!(partial.size.height > initial.size.height && partial.size.height < px(82.));
    cx.simulate_keystrokes("escape");
    draw(cx);
    cx.executor().advance_clock(Duration::from_millis(40));
    draw(cx);
    assert_eq!(cx.debug_bounds("delay-list").unwrap(), partial);
    cx.simulate_keystrokes("enter");
    draw(cx);
    assert_eq!(cx.debug_bounds("delay-list").unwrap(), partial);
    cx.update(|_, cx| cx.set_reduce_motion(true));
    draw(cx);
    let full = cx.debug_bounds("delay-list").unwrap();
    assert_eq!(full.size.height, px(82.));
    assert_eq!(full.right(), end.right());
    assert_eq!(
        cx.debug_bounds("second").unwrap().center().y,
        end.center().y
    );
}

#[gpui::test]
fn menu_trigger_exposes_click_expand_and_collapse(cx: &mut gpui::TestAppContext) {
    use crate::widgets::a11y::{capture_in_render, inspect_node};
    use gpui::AppContext as _;

    let slot = cx.new(|cx| PopupSlot::new(cx));
    let node = capture_in_render(cx, move |window, cx| {
        for (id, expanded) in [("closed", false), ("open", true), ("closing", false)] {
            if expanded {
                slot.update(cx, |s, cx| s.open_with(Some(0), window, cx));
            } else {
                slot.update(cx, |s, _| s.close());
            }
            let field = FacetSelect::new(id, "Time").field(&slot, window, cx);
            assert_eq!(inspect_node(&field).unwrap().is_expanded(), Some(expanded));
        }
        let el = div().id("test-button").role(Role::Button);

        let popup = Popup::command("test-menu".into(), Anchor::TopLeft, 200., window, cx);
        let el = popup.trigger(el, |_, _| Some(0), cx);

        inspect_node(&el).unwrap()
    });
    for action in [
        AccessibleAction::Click,
        AccessibleAction::Expand,
        AccessibleAction::Collapse,
    ] {
        assert!(node.supports_action(action), "{action:?}");
    }
}

#[gpui::test]
fn high_contrast_armed_delay_keeps_contrast_at_rest_and_hover(cx: &mut gpui::TestAppContext) {
    use crate::widgets::a11y::{capture_in_render, contrast_ratio, windows_contrast_themes};

    cx.update(|cx| cx.set_reduce_motion(true));
    capture_in_render(cx, |window, cx| {
        for (name, hc) in windows_contrast_themes() {
            let p = Palette::high_contrast(&hc);
            let delay = FacetSelect::new(name, "Delay").delay(0.3);
            for hovered in [false, true] {
                let (base, _) = delay.fill(hovered, false, &p, window, cx);
                let (bg, label, chev) =
                    delay.field_colours(&p, base, (hovered, false, true), (1.0, 0.0));
                assert!(contrast_ratio(label, bg.into()) >= 4.5, "{name} {hovered}");
                assert!(contrast_ratio(chev, bg.into()) >= 4.5, "{name} {hovered}");
            }
        }
    });
}

#[gpui::test]
fn alt_space_propagates_past_focused_select_and_open_list(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;

    struct KeyHost(Entity<ScrollSelectHost>, Rc<Cell<usize>>);
    impl gpui::Render for KeyHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let alt_spaces = Rc::clone(&self.1);
            div()
                .size_full()
                .on_key_down(move |e: &KeyDownEvent, _, _| {
                    if e.keystroke.key == "space" && e.keystroke.modifiers.alt {
                        alt_spaces.set(alt_spaces.get() + 1);
                    }
                })
                .child(self.0.clone())
        }
    }

    cx.update(|cx| {
        crate::app::init_keyboard(cx);
        cx.set_reduce_motion(true);
    });
    let (picks, alt_spaces) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let (_, cx) = cx.add_window_view(|_, cx| {
        let inner = cx.new(|_| ScrollSelectHost {
            count: 4,
            selected: 0,
            picks: Rc::clone(&picks),
        });
        KeyHost(inner, Rc::clone(&alt_spaces))
    });
    draw(cx);
    cx.simulate_keystrokes("tab alt-space");
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_none());
    assert_eq!(alt_spaces.get(), 1);
    cx.simulate_keystrokes("space down alt-space");
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_some());
    assert_eq!((picks.get(), alt_spaces.get()), (0, 2));
    cx.simulate_keystrokes("space");
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_none());
    assert_eq!(picks.get(), 1);
}

#[gpui::test]
fn outside_page_scroll_closes_list_returns_focus_and_scrolls_page(cx: &mut gpui::TestAppContext) {
    use gpui::{
        AppContext as _, Modifiers, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, size,
    };

    struct ScrollPageHost(ScrollHandle, Entity<ScrollSelectHost>);
    impl gpui::Render for ScrollPageHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .w(px(420.))
                .h_full()
                .child(SmoothScroll::new(
                    "page-scroll",
                    &self.0,
                    div()
                        .id("page-body")
                        .size_full()
                        .track_scroll(&self.0)
                        .overflow_y_scroll()
                        .child(
                            div()
                                .w_full()
                                .h(px(1200.))
                                .pt(px(40.))
                                .child(self.1.clone()),
                        ),
                ))
        }
    }

    cx.update(|cx| {
        crate::app::init_keyboard(cx);
        cx.set_reduce_motion(true);
    });
    let (host, cx) = cx.add_window_view(|_, cx| {
        let inner = cx.new(|_| ScrollSelectHost {
            count: 18,
            selected: 0,
            picks: Rc::default(),
        });
        ScrollPageHost(ScrollHandle::new(), inner)
    });
    cx.simulate_resize(size(px(420.), px(260.)));
    draw(cx);
    draw(cx);

    let scroll = |cx: &mut gpui::VisualTestContext, pos, dy| {
        cx.simulate_mouse_move(pos, None, Modifiers::default());
        cx.simulate_event(ScrollEvent {
            position: pos,
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        });
        draw(cx);
    };

    let field = cx.debug_bounds("scroll-combo").expect("field");
    // While the list still unrolls, only its visible part is the list.
    cx.update(|_, cx| cx.set_reduce_motion(false));
    cx.simulate_click(field.center(), Modifiers::default());
    draw(cx);
    let below = point(field.center().x, field.bottom() + px(60.));
    scroll(cx, below, -40.);
    cx.update(|_, cx| cx.set_reduce_motion(true));
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_none());
    host.update(cx, |h, _| h.0.set_offset(Default::default()));
    draw(cx);

    cx.simulate_click(field.center(), Modifiers::default());
    draw(cx);
    let list = cx.debug_bounds("scroll-combo-list").expect("list open");

    // Scrolling inside the long list scrolls the list and leaves it open and the page still.
    let last_before = cx.debug_bounds("last-option").expect("last").top();
    scroll(cx, list.center(), -40.);
    assert!(cx.debug_bounds("scroll-combo-list").is_some());
    assert!(cx.debug_bounds("last-option").expect("last").top() < last_before);
    assert_eq!(cx.read(|cx| host.read(cx).0.offset().y), px(0.));

    // Scrolling outside closes the list, scrolls the page past the trigger, and returns focus.
    scroll(cx, point(list.left() - px(8.), px(120.)), -120.);
    assert!(cx.debug_bounds("scroll-combo-list").is_none());
    assert!(cx.read(|cx| host.read(cx).0.offset().y) < px(0.));
    cx.simulate_keystrokes("space");
    draw(cx);
    assert!(cx.debug_bounds("scroll-combo-list").is_some());
}
