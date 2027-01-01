//! A button that opens Facet's floating menu ([`crate::widgets::facet_menu`]): the subtle
//! "…" of a command bar, the standard "…" beside a card's buttons, or the chevron half of a
//! split button on the accent. Every command menu in Facet opens this way, as the tray menu
//! does: one surface, fading in and sliding 8 DIPs down from its button over 167 ms.

use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AccessibleAction, Anchor, AnyElement, App, Div, Edges, ElementId, FocusHandle, Hsla,
    InteractiveElement, Interactivity, IntoElement, KeyDownEvent, MouseButton, ParentElement,
    RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement as _, StyleRefinement,
    Styled, Window, anchored, canvas, deferred, div, point, px,
};

use crate::theme::{RADIUS_CONTROL, palette};
use crate::widgets::controls::{
    ACCENT_HOVER, ACCENT_PRESS, control_bevel, focus_ring, shows_focus,
};
use crate::widgets::facet_menu::{MenuEntry, Opening, PopupSlot, render_surface};
use crate::widgets::icon::glyph;
use crate::widgets::motion::{chevron_dip, faded};
use crate::widgets::tooltip::{tip, tip_delay_in};

/// Builds a menu's entries whenever the menu is open.
type EntriesBuilder = Rc<dyn Fn(&App) -> Vec<MenuEntry>>;

/// How a [`MenuButton`] looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MenuButtonKind {
    /// No fill until the pointer comes: the "…" at the end of a command bar.
    #[default]
    Subtle,
    /// The chevron half of a split button whose fill (the accent) is its parent's.
    SplitAccent,
    /// A standard push button's fill and edge: the "…" beside a card's other buttons.
    Standard,
}

/// A button that opens a unified Facet menu through [`MenuButton::facet_menu`].
#[derive(IntoElement)]
pub struct MenuButton {
    base: Stateful<Div>,
    kind: MenuButtonKind,
    glyph: &'static str,
    glyph_size: f32,
    compact: bool,
    dim_inactive: bool,
    name: SharedString,
    open: bool,
    /// The keyboard focus's handle, when its owner keeps it (to focus the button itself).
    focus: Option<FocusHandle>,
    children: Vec<AnyElement>,
}

impl MenuButton {
    /// A button showing the glyph `code`, named `name` for screen readers.
    pub fn new(
        id: impl Into<ElementId>,
        code: &'static str,
        name: impl Into<SharedString>,
    ) -> MenuButton {
        MenuButton {
            base: div().id(id.into()),
            kind: MenuButtonKind::Subtle,
            glyph: code,
            glyph_size: 16.0,
            compact: false,
            dim_inactive: false,
            name: name.into(),
            open: false,
            focus: None,
            children: Vec::new(),
        }
    }

    /// Takes the keyboard focus through `handle` instead of a handle of its own, so its
    /// owner can put the focus back on it.
    pub fn focus(mut self, handle: &FocusHandle) -> MenuButton {
        self.focus = Some(handle.clone());
        self
    }

    /// Compact `32×28` title-bar button size (`14 px` glyph) centred cleanly inside a `32`-DIP
    /// WinUI 3 title bar alongside `40×28` Back and `46×32` caption buttons.
    pub fn compact(mut self) -> MenuButton {
        self.compact = true;
        if self.kind != MenuButtonKind::SplitAccent {
            self.glyph_size = 14.0;
        }
        self
    }

    /// Dims the button's glyph to [`crate::widgets::title_bar::DEACTIVATED_OPACITY`] (`0.5`)
    /// when the window is inactive (unless hovered, pressed, or open), matching title-bar chrome.
    pub fn dim_when_inactive(mut self) -> MenuButton {
        self.dim_inactive = true;
        self
    }

    /// Its look.
    pub fn kind(mut self, kind: MenuButtonKind) -> MenuButton {
        self.kind = kind;
        if kind == MenuButtonKind::SplitAccent {
            self.glyph_size = 10.0;
        }
        self
    }

    /// Registers a handler for an AccessKit action on this menu trigger button.
    pub(crate) fn on_a11y_action(
        mut self,
        action: AccessibleAction,
        listener: impl FnMut(Option<&gpui::accesskit::ActionData>, &mut Window, &mut App) + 'static,
    ) -> MenuButton {
        self.base = self.base.on_a11y_action(action, listener);
        self
    }

    /// The unified Facet menu this button opens, anchored at `anchor` below the button.
    pub fn facet_menu(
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

/// Index of the first (or last, when `from_end`) enabled item in `entries`.
fn initial_enabled_ix(entries: &[MenuEntry], from_end: bool) -> Option<usize> {
    let items: Vec<bool> = entries
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Item(it) => Some(it.disabled),
            MenuEntry::Separator => None,
        })
        .collect();
    if from_end {
        items.iter().rposition(|disabled| !disabled)
    } else {
        items.iter().position(|disabled| !disabled)
    }
}

impl RenderOnce for FacetMenuButton {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = self
            .button
            .base
            .interactivity()
            .element_id
            .clone()
            .unwrap_or_else(|| ElementId::from("menu-button"));
        let slot =
            window.use_keyed_state(ElementId::from((id.clone(), "menu-slot")), cx, |_, cx| {
                PopupSlot::new(cx)
            });
        // A handle the owner keeps is the one the menu gives the focus back to.
        if let Some(focus) = self.button.focus.clone()
            && slot.read(cx).trigger_focus != focus
        {
            slot.update(cx, |s, _| s.trigger_focus = focus);
        }
        let open = slot.read(cx).open;
        let bounds_cell = Rc::clone(&slot.read(cx).trigger_bounds);
        self.button.open = open;

        let slot_click = slot.clone();
        let slot_key = slot.clone();
        let slot_a11y_click = slot.clone();
        let slot_a11y_expand = slot.clone();
        let slot_a11y_collapse = slot.clone();
        let entries_key = Rc::clone(&self.entries);
        let entries_a11y_click = Rc::clone(&self.entries);
        let entries_a11y_expand = Rc::clone(&self.entries);
        let trigger = self
            .button
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                slot_click.update(cx, |s, cx| s.click_trigger(open, None, window, cx));
                window.refresh();
            })
            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                let from_end = match e.keystroke.key.as_str() {
                    "enter" | "space" | "down" => false,
                    "up" => true,
                    _ => return,
                };
                cx.stop_propagation();
                let first = initial_enabled_ix(&entries_key(cx), from_end);
                slot_key.update(cx, |s, cx| s.open_with(first, window, cx));
                window.refresh();
            })
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                let was_open = slot_a11y_click.read(cx).open;
                if was_open {
                    slot_a11y_click.update(cx, |s, _| s.close());
                } else {
                    let first = initial_enabled_ix(&entries_a11y_click(cx), false);
                    slot_a11y_click.update(cx, |s, cx| s.open_with(first, window, cx));
                }
                window.refresh();
            })
            .on_a11y_action(AccessibleAction::Expand, move |_, window, cx| {
                if !slot_a11y_expand.read(cx).open {
                    let first = initial_enabled_ix(&entries_a11y_expand(cx), false);
                    slot_a11y_expand.update(cx, |s, cx| s.open_with(first, window, cx));
                    window.refresh();
                }
            })
            .on_a11y_action(AccessibleAction::Collapse, move |_, window, cx| {
                if slot_a11y_collapse.read(cx).open {
                    slot_a11y_collapse.update(cx, |s, _| s.close());
                    window.refresh();
                }
            })
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_cell.set(bounds);
                    },
                    |_, (), _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        // Open, or fading away after it closed.
        let popup = slot
            .read(cx)
            .shown
            .then(|| {
                let b = slot.read(cx).trigger_bounds.get();
                let pos = match self.anchor {
                    Anchor::TopRight => point(b.right(), b.bottom() + px(4.0)),
                    _ => point(b.left(), b.bottom() + px(4.0)),
                };
                let entries = (self.entries)(cx);
                render_surface(
                    &id,
                    &slot,
                    entries,
                    self.width,
                    Opening::Command,
                    crate::widgets::facet_menu::MenuMetrics::Facet,
                    false,
                    window,
                    cx,
                )
                .map(|surface| {
                    deferred(
                        anchored()
                            .anchor(self.anchor)
                            .position(pos)
                            .snap_to_window_with_margin(Edges::all(px(8.0)))
                            .child(surface),
                    )
                    .with_priority(1)
                })
            })
            .flatten();

        div()
            .flex_none()
            .child(trigger)
            .when_some(popup, |this, p| this.child(p))
    }
}

impl Styled for MenuButton {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl InteractiveElement for MenuButton {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }
}

impl ParentElement for MenuButton {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for MenuButton {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = palette(cx);
        let id = self
            .base
            .interactivity()
            .element_id
            .clone()
            .unwrap_or_else(|| ElementId::from("menu-button"));
        let slot =
            window.use_keyed_state(ElementId::from((id.clone(), "menu-slot")), cx, |_, cx| {
                PopupSlot::new(cx)
            });
        let (hovered, is_pressed, slot_focus) = {
            let s = slot.read(cx);
            (
                s.trigger_hovered,
                s.trigger_pressed,
                s.trigger_focus.clone(),
            )
        };
        let focus = self.focus.unwrap_or(slot_focus).tab_stop(true);
        let ring = shows_focus(&focus, window);
        let open = self.open;
        let standard = self.kind == MenuButtonKind::Standard;
        let (radius, text, hover_fill, pressed, lit_fill): (f32, Hsla, Hsla, Hsla, Hsla) =
            match self.kind {
                MenuButtonKind::Subtle => (
                    RADIUS_CONTROL,
                    p.text,
                    p.quiet_hover,
                    p.quiet_pressed,
                    p.quiet,
                ),
                MenuButtonKind::Standard => (
                    RADIUS_CONTROL,
                    p.text,
                    p.ctrl_hover,
                    p.ctrl_pressed,
                    p.ctrl_hover,
                ),
                MenuButtonKind::SplitAccent => {
                    let veil = if p.dark { Hsla::black() } else { Hsla::white() };
                    (
                        0.0,
                        p.on_accent,
                        veil.opacity(ACCENT_HOVER),
                        veil.opacity(ACCENT_PRESS),
                        veil.opacity(0.14),
                    )
                }
            };
        // Open, hovered and at rest blend into one another (83 ms). Only run the transition
        // this button kind renders.
        let fill = if standard {
            faded(
                &id,
                "button-fill",
                if hovered || open {
                    p.ctrl_hover
                } else {
                    p.ctrl
                },
                window,
                cx,
            )
        } else {
            faded(
                &id,
                "quiet-fill",
                if open {
                    lit_fill
                } else if hovered {
                    hover_fill
                } else {
                    hover_fill.opacity(0.0)
                },
                window,
                cx,
            )
        };
        let show_std_bevel = standard && !is_pressed;
        let chevron_y = if self.kind == MenuButtonKind::SplitAccent {
            chevron_dip(&id, is_pressed, window, cx)
        } else {
            0.0
        };
        let delay = tip_delay_in(cx);
        let s_hover = slot.clone();
        let s_down = slot.clone();
        let s_up = slot.clone();
        let s_out = slot;
        let hc_lit = p.high_contrast
            && self.kind != MenuButtonKind::SplitAccent
            && (hovered || is_pressed || (standard && open));
        let fg = if hc_lit {
            p.on_accent
        } else if is_pressed && self.kind != MenuButtonKind::SplitAccent {
            p.text_secondary
        } else {
            text
        };
        let glyph_alpha = if self.dim_inactive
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
        let height = if self.compact && self.kind != MenuButtonKind::SplitAccent {
            28.0
        } else {
            32.0
        };
        self.base
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .h(px(height))
            .map(|this| match self.kind {
                MenuButtonKind::Subtle | MenuButtonKind::Standard => {
                    this.w(px(32.0)).rounded(px(radius))
                }
                MenuButtonKind::SplitAccent => this.w(px(28.0)).rounded_r(px(RADIUS_CONTROL)),
            })
            .text_color(fg)
            .cursor_pointer()
            .role(Role::Button)
            .aria_label(self.name.clone())
            .aria_expanded(open)
            // An icon-only button names itself after the pointer rests on it.
            .when(self.kind != MenuButtonKind::SplitAccent && !open, |this| {
                this.tooltip(tip(self.name.clone()))
                    .tooltip_show_delay(delay)
            })
            .track_focus(&focus)
            .on_hover(move |over, window, cx| {
                if s_hover.read(cx).trigger_hovered != *over {
                    s_hover.update(cx, |s, _| s.trigger_hovered = *over);
                    window.refresh();
                }
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                if !s_down.read(cx).trigger_pressed {
                    s_down.update(cx, |s, _| s.trigger_pressed = true);
                    window.refresh();
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, window, cx| {
                if s_up.read(cx).trigger_pressed {
                    s_up.update(cx, |s, _| s.trigger_pressed = false);
                    window.refresh();
                }
            })
            .on_mouse_up_out(MouseButton::Left, move |_, window, cx| {
                if s_out.read(cx).trigger_pressed {
                    s_out.update(cx, |s, _| s.trigger_pressed = false);
                    window.refresh();
                }
            })
            .when(standard, |this| {
                this.border_1()
                    .border_color(p.ctrl_stroke)
                    .when(show_std_bevel, |this| this.shadow(control_bevel(&p)))
            })
            .map(|this| {
                if standard || fill.a > 0.0 {
                    this.bg(if is_pressed { pressed } else { fill })
                } else {
                    this
                }
            })
            .active(move |s| {
                let s = s.bg(pressed).shadow(Vec::new());
                if self.kind == MenuButtonKind::SplitAccent {
                    s
                } else if p.high_contrast {
                    s.text_color(p.on_accent)
                } else {
                    s.text_color(p.text_secondary)
                }
            })
            .child(
                glyph(self.glyph, self.glyph_size)
                    .when(chevron_y != 0.0, |this| this.relative().top(px(chevron_y)))
                    .when(glyph_alpha < 1.0, |this| this.opacity(glyph_alpha)),
            )
            .children(self.children)
            .when(ring, |this| this.child(focus_ring(RADIUS_CONTROL, &p)))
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
                            MenuEntry::Item(MenuItem::new("Run").on_select(move |_, _| {
                                picked.set(picked.get() + 1);
                            })),
                        ]
                    }),
            )
        }
    }

    #[gpui::test]
    fn clicking_an_open_menu_button_closes_it(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (_, cx) = cx.add_window_view(|_, _| MenuBtnHost {
            picked: Rc::default(),
        });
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
}
