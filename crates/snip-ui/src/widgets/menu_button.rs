//! Home's title bar and split button and Settings' folder button use the same popup.
//! Match the tray's command menus with an 8 DIP slide and a shorter fade.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, App, Div, ElementId, Hsla, InteractiveElement, Interactivity, IntoElement,
    ParentElement, RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Window, div, px,
};

use crate::theme::{Palette, RADIUS_CONTROL, palette};
use crate::widgets::controls::{ACCENT_HOVER, ACCENT_PRESS, control_bevel};
use crate::widgets::facet_menu::{MenuEntry, Popup, step_enabled};
use crate::widgets::icon::glyph;
use crate::widgets::motion::{chevron_dip, faded};
use crate::widgets::tooltip::{tip, tip_delay_in};

/// Builds a menu's entries whenever the menu is open.
type EntriesBuilder = Rc<dyn Fn(&App) -> Vec<MenuEntry>>;

/// How a [`MenuButton`] looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuButtonKind {
    /// Sized to sit beside Back and the caption buttons. Its glyph dims with the inactive bar.
    TitleBar,
    /// The chevron half of a split button whose fill (the accent) is its parent's.
    SplitAccent,
    /// A standard push button's fill and edge: the "…" beside a card's other buttons.
    Standard,
}

/// A button that opens a unified Facet menu through [`MenuButton::facet_menu`].
pub struct MenuButton {
    id: ElementId,
    base: Stateful<Div>,
    kind: MenuButtonKind,
    glyph: &'static str,
    name: SharedString,
}

impl MenuButton {
    /// A title-bar button named `name` for screen readers.
    pub fn new(
        id: impl Into<ElementId>,
        code: &'static str,
        name: impl Into<SharedString>,
    ) -> MenuButton {
        let id = id.into();
        MenuButton {
            base: div().id(id.clone()),
            id,
            kind: MenuButtonKind::TitleBar,
            glyph: code,
            name: name.into(),
        }
    }

    /// Its look.
    pub fn kind(mut self, kind: MenuButtonKind) -> MenuButton {
        self.kind = kind;
        self
    }

    /// The unified Facet menu this button opens, anchored at `anchor` below the button.
    pub(crate) fn facet_menu(
        self,
        anchor: Anchor,
        width: f32,
        entries: impl Fn(&App) -> Vec<MenuEntry> + 'static,
    ) -> FacetMenuButton {
        FacetMenuButton {
            button: self,
            anchor,
            width,
            entries: Rc::new(entries),
        }
    }
}

/// A [`MenuButton`] paired with Facet's unified floating menu.
#[derive(IntoElement)]
pub struct FacetMenuButton {
    button: MenuButton,
    anchor: Anchor,
    width: f32,
    entries: EntriesBuilder,
}

impl InteractiveElement for MenuButton {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl RenderOnce for FacetMenuButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let popup = Popup::command(self.button.id.clone(), self.anchor, self.width, window, cx);
        let button = self.button.render(&popup, window, cx);
        let entries = self.entries.clone();
        let trigger = popup.trigger(
            button,
            move |cx, last| {
                let entries = entries(cx);
                let disabled = entries.iter().filter_map(|entry| match entry {
                    MenuEntry::Item(item) => Some(item.disabled),
                    MenuEntry::Separator => None,
                });
                step_enabled(disabled, None, !last)
            },
            cx,
        );
        popup.render(trigger, false, move |cx| (self.entries)(cx), window, cx)
    }
}

impl MenuButton {
    fn fill(
        &self,
        hovered: bool,
        open: bool,
        p: &Palette,
        window: &mut Window,
        cx: &mut App,
    ) -> (Hsla, Hsla) {
        let (rest, hover, pressed, lit) = match self.kind {
            MenuButtonKind::TitleBar => (
                p.quiet_hover.opacity(0.),
                p.quiet_hover,
                p.quiet_pressed,
                p.quiet,
            ),
            MenuButtonKind::Standard => (p.ctrl, p.ctrl_hover, p.ctrl_pressed, p.ctrl_hover),
            MenuButtonKind::SplitAccent => {
                let veil = if p.dark { Hsla::black() } else { Hsla::white() };
                (
                    veil.opacity(0.),
                    veil.opacity(ACCENT_HOVER),
                    veil.opacity(ACCENT_PRESS),
                    veil.opacity(0.14),
                )
            }
        };
        let target = if open {
            lit
        } else if hovered {
            hover
        } else {
            rest
        };
        // Rest, hover and open share one 83 ms fade so each can interrupt the others.
        let channel = if self.kind == MenuButtonKind::Standard {
            "button-fill"
        } else {
            "quiet-fill"
        };
        (faded(&self.id, channel, target, window, cx), pressed)
    }

    fn render(self, popup: &Popup, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        let p = palette(cx);
        let open = popup.open(cx);
        let state = popup.slot.read(cx);
        let hovered = state.trigger_hovered;
        let is_pressed = state.trigger_pressed;
        let standard = self.kind == MenuButtonKind::Standard;
        let split = self.kind == MenuButtonKind::SplitAccent;
        let (fill, pressed) = self.fill(hovered, open, &p, window, cx);
        let chevron_y = if split {
            chevron_dip(&self.id, is_pressed, window, cx)
        } else {
            0.
        };
        let delay = tip_delay_in(window, cx);
        let fg = if split || p.high_contrast && (hovered || is_pressed || (standard && open)) {
            p.on_accent
        } else if is_pressed {
            p.text_secondary
        } else {
            p.text
        };
        let title = self.kind == MenuButtonKind::TitleBar;
        let glyph_alpha = if title
            && !p.high_contrast
            && !window.is_window_active()
            && !hovered
            && !is_pressed
            && !open
        {
            crate::widgets::title_bar::DEACTIVATED_OPACITY
        } else {
            1.0
        };
        let height = if title { 28. } else { 32. };
        let glyph_size = match self.kind {
            MenuButtonKind::SplitAccent => 10.,
            MenuButtonKind::TitleBar => 14.,
            MenuButtonKind::Standard => 16.,
        };
        self.base
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(height))
            .map(|this| {
                if split {
                    this.w(px(28.)).rounded_r(px(RADIUS_CONTROL))
                } else {
                    this.w(px(32.)).rounded(px(RADIUS_CONTROL))
                }
            })
            .text_color(fg)
            .role(Role::Button)
            .aria_label(self.name.clone())
            .aria_expanded(open)
            // An icon-only button names itself after the pointer rests on it.
            .when(!split && !open, |this| {
                this.tooltip(tip(self.name.clone()))
                    .tooltip_show_delay(delay)
            })
            .when(standard, |this| {
                this.border_1()
                    .border_color(p.ctrl_stroke)
                    .when(!is_pressed, |this| this.shadow(control_bevel(&p)))
            })
            .when(standard || fill.a > 0., |this| {
                this.bg(if is_pressed { pressed } else { fill })
            })
            .active(move |s| {
                let s = s.bg(pressed).shadow(Vec::new());
                if split {
                    s
                } else if p.high_contrast {
                    s.text_color(p.on_accent)
                } else {
                    s.text_color(p.text_secondary)
                }
            })
            .child(
                glyph(self.glyph, glyph_size)
                    .when(chevron_y != 0.0, |this| this.relative().top(px(chevron_y)))
                    .when(glyph_alpha < 1.0, |this| this.opacity(glyph_alpha)),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{Anchor, Context, IntoElement, Render, TestAppContext, Window, div, prelude::*};

    use super::{MenuButton, MenuButtonKind};
    use crate::widgets::draw;
    use crate::widgets::facet_menu::{MenuEntry, MenuItem};
    use crate::widgets::icon::glyph;

    #[derive(Default)]
    struct MenuBtnHost {
        picked: Rc<Cell<u32>>,
    }

    impl Render for MenuBtnHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let picked = Rc::clone(&self.picked);
            div().p_4().child(
                MenuButton::new("test-more", glyph::MORE, "More options")
                    .kind(MenuButtonKind::Standard)
                    .debug_selector(|| "more-button".into())
                    .facet_menu(Anchor::TopLeft, 200.0, move |_| {
                        let picked = Rc::clone(&picked);
                        vec![
                            MenuEntry::Item(
                                MenuItem::new("Unavailable")
                                    .disabled(true)
                                    .test_selector("unavailable"),
                            ),
                            MenuEntry::Item(MenuItem::new("Run").test_selector("run").on_select(
                                move |_, _| {
                                    picked.set(picked.get() + 1);
                                },
                            )),
                            MenuEntry::Separator,
                            MenuEntry::Item(
                                MenuItem::new("Toggle").switch(true).test_selector("toggle"),
                            ),
                            MenuEntry::Item(
                                MenuItem::new("Capture")
                                    .closes_at_once()
                                    .test_selector("capture"),
                            ),
                        ]
                    }),
            )
        }
    }

    #[gpui::test]
    fn clicking_an_open_menu_button_closes_it(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (_, cx) = cx.add_window_view(|_, _| MenuBtnHost::default());
        draw(cx);
        let button = cx.debug_bounds("more-button").unwrap().center();
        for open in [true, false, true] {
            cx.simulate_click(button, gpui::Modifiers::default());
            draw(cx);
            assert_eq!(cx.debug_bounds("unavailable").is_some(), open);
        }
    }

    #[gpui::test]
    fn a11y_menu_button_keyboard_open_focuses_first_enabled_item(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::app::init_keyboard(cx);
            cx.set_reduce_motion(true);
        });
        let picked = Rc::new(Cell::new(0));
        let picked_for_host = Rc::clone(&picked);
        let (_, cx) = cx.add_window_view(move |_, _| MenuBtnHost {
            picked: picked_for_host,
        });
        draw(cx);
        cx.simulate_keystrokes("tab");
        draw(cx);
        cx.simulate_keystrokes("enter");
        draw(cx);
        cx.simulate_keystrokes("enter");
        draw(cx);
        assert_eq!(
            picked.get(),
            1,
            "keyboard open on FacetMenuButton must focus the first enabled item"
        );
    }

    #[gpui::test]
    fn switch_stays_open_capture_skips_fade_and_outside_click_dismisses(cx: &mut TestAppContext) {
        let settle = |cx: &mut gpui::VisualTestContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(200));
            draw(cx);
        };
        cx.update(crate::app::init_keyboard);
        let (_, cx) = cx.add_window_view(|_, _| MenuBtnHost::default());
        draw(cx);
        let button = cx.debug_bounds("more-button").unwrap();
        cx.simulate_click(button.center(), Default::default());
        draw(cx);
        let start = cx.debug_bounds("unavailable").unwrap();
        settle(cx);
        let first = cx.debug_bounds("unavailable").unwrap();
        let run = cx.debug_bounds("run").unwrap();
        assert_eq!(first.top() - start.top(), gpui::px(8.));
        assert_eq!(first.size.height, gpui::px(36.));
        assert_eq!(run.top() - first.bottom(), gpui::px(2.));
        let toggle = cx.debug_bounds("toggle").unwrap();
        cx.simulate_click(toggle.center(), Default::default());
        draw(cx);
        settle(cx);
        let capture = cx.debug_bounds("capture").unwrap();
        cx.simulate_click(capture.center(), Default::default());
        draw(cx);
        assert!(cx.debug_bounds("capture").is_none());
        cx.simulate_keystrokes("tab");
        draw(cx);
        cx.simulate_keystrokes("up");
        draw(cx);
        settle(cx);
        assert!(cx.debug_bounds("capture").is_some());
        cx.simulate_keystrokes("space");
        draw(cx);
        assert!(cx.debug_bounds("capture").is_none());
        cx.simulate_click(button.center(), Default::default());
        draw(cx);
        settle(cx);
        cx.simulate_click(gpui::point(gpui::px(1.), gpui::px(1.)), Default::default());
        draw(cx);
        assert!(cx.debug_bounds("capture").is_some());
        settle(cx);
        assert!(cx.debug_bounds("capture").is_none());
    }

    #[gpui::test]
    fn menu_closes_when_another_window_activates(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let other = cx.add_window(|_, _| MenuBtnHost::default());
        let (_, cx) = cx.add_window_view(|_, _| MenuBtnHost::default());
        cx.update(|window, _| window.activate_window());
        draw(cx);
        let button = cx.debug_bounds("more-button").unwrap();
        cx.simulate_click(button.center(), Default::default());
        draw(cx);
        assert!(cx.debug_bounds("capture").is_some());
        other
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
        draw(cx);
        assert!(cx.debug_bounds("capture").is_none());
    }

    #[gpui::test]
    fn command_pick_returns_focus_to_the_same_button(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::app::init_keyboard(cx);
            cx.set_reduce_motion(true);
        });
        let (_, cx) = cx.add_window_view(|_, _| MenuBtnHost::default());
        draw(cx);
        cx.simulate_keystrokes("tab");
        draw(cx);
        let button = cx.update(|window, cx| window.focused(cx).unwrap());
        cx.simulate_keystrokes("down");
        draw(cx);
        let row = cx.debug_bounds("run").unwrap();
        cx.simulate_click(row.center(), Default::default());
        draw(cx);
        assert!(cx.debug_bounds("run").is_none());
        assert!(
            cx.update(|window, _| button.is_focused(window)),
            "focus left the trigger"
        );
        cx.simulate_keystrokes("up");
        draw(cx);
        assert!(cx.debug_bounds("capture").is_some());
    }

    #[gpui::test]
    fn alt_space_propagates_past_focused_menu_button_and_open_menu(cx: &mut TestAppContext) {
        struct KeyHost(gpui::Entity<MenuBtnHost>, Rc<Cell<u32>>);
        impl Render for KeyHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let alt_spaces = Rc::clone(&self.1);
                div()
                    .on_key_down(move |e: &gpui::KeyDownEvent, _, _| {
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
        let (picked, alt_spaces) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
        let (_, cx) = cx.add_window_view(|_, cx| {
            let inner = cx.new(|_| MenuBtnHost {
                picked: Rc::clone(&picked),
            });
            KeyHost(inner, Rc::clone(&alt_spaces))
        });
        draw(cx);
        cx.simulate_keystrokes("tab alt-space");
        draw(cx);
        assert!(cx.debug_bounds("run").is_none());
        assert_eq!(alt_spaces.get(), 1);
        cx.simulate_keystrokes("space alt-space");
        draw(cx);
        assert!(cx.debug_bounds("run").is_some());
        assert_eq!((picked.get(), alt_spaces.get()), (0, 2));
        cx.simulate_keystrokes("space");
        draw(cx);
        assert_eq!(picked.get(), 1);
    }
}
