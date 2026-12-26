//! The Quick markup toolbar by keyboard: Tab goes on from the capture bar's last control into the toolbar, in its
//! visual order, and Shift+Tab back; Left and Right move along the toolbar; Enter or Space
//! presses the focused button as a click does (a tool not chosen is chosen, the chosen one
//! opens its flyout); Alt+Down opens the focused tool's flyout (choosing the tool first),
//! its first item focused. In an open flyout the arrows and Tab move the focus, Enter or
//! Space picks the focused item, Left and Right on its slider step it (Home and End send it
//! to its ends), and Esc (or
//! Alt+Down again) closes it, the focus back on its button. Esc on a focused toolbar button
//! gives the focus back to the selection; the next Esc does what it did before. The focus
//! shows as the bars' focus ring; a mouse press takes it away.
//!
//! The arrows are the toolbar's only while one of its buttons has the focus (or a flyout is
//! open, where they did nothing before): otherwise they keep their meanings (a selected
//! shape's, keyboard selection's, the pointer's nudge).

use std::mem::{Discriminant, discriminant};

use snip_geometry::{Point, Rect};
use snip_render::{Bar, Control, ControlId, ControlState, FlyoutKind};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};

use super::misclick::bar_away;
use super::{Mods, Session, State};
use crate::markup::flyout_owner;
use crate::text_actions::remove_all_redactions;

fn enabled(controls: &[Control]) -> impl Iterator<Item = &Control> {
    controls
        .iter()
        .filter(|c| c.state != ControlState::Disabled)
}

fn centre(r: Rect) -> Point {
    Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    }
}

fn has(bar: &Bar, id: ControlId) -> bool {
    bar.controls.iter().any(|c| c.id == id)
}

/// Whether `id` is a button of the toolbar as shown.
pub(super) fn on_toolbar(s: &Session, id: ControlId) -> bool {
    s.markup.shown_toolbar().is_some_and(|b| has(b, id))
}

/// Whether toolbar button `id` has a flyout.
fn opens_flyout(id: ControlId) -> bool {
    matches!(
        id,
        ControlId::Pen
            | ControlId::Highlighter
            | ControlId::Eraser
            | ControlId::Shapes
            | ControlId::Blur
            | ControlId::RedactOptions
    )
}

/// The control Tab (Shift+Tab, `backwards`) takes the focus to from `from` along
/// `controls`, as [`Bar::next_focus`] does on one bar: wrapping round, skipping disabled
/// ones; from none (or one not there), the first (the last).
fn next_along(
    controls: &[&Control],
    from: Option<ControlId>,
    backwards: bool,
) -> Option<ControlId> {
    let on: Vec<ControlId> = controls
        .iter()
        .filter(|c| c.state != ControlState::Disabled)
        .map(|c| c.id)
        .collect();
    let n = on.len();
    if n == 0 {
        return None;
    }
    let all = from.and_then(|id| controls.iter().position(|c| c.id == id));
    let at = all.map(|i| {
        controls[..i]
            .iter()
            .filter(|c| c.state != ControlState::Disabled)
            .count()
    });
    let current_on = from.is_some_and(|id| on.contains(&id));
    let i = match (at, backwards) {
        (None, false) => 0,
        (None, true) => n - 1,
        (Some(i), false) if current_on => (i + 1) % n,
        (Some(i), false) => i % n,
        (Some(i), true) => (i + n - 1) % n,
    };
    on.get(i).copied()
}

impl State {
    /// The toolbar's and its flyout's keys, before the overlay's others (after the access
    /// keys and the colour picker's). True when the key was used.
    pub(super) fn toolbar_key(&mut self, vk: u16, mods: Mods) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        // A focus on a toolbar that went (the selection cleared, a drag hid it) goes too.
        if let Some(f) = s.focus
            && !has(&s.bar, f)
            && !on_toolbar(s, f)
        {
            s.focus = None;
        }
        if s.markup.flyout.is_none() {
            s.flyout_focus = None;
        }
        if s.press.is_some() || mods.ctrl {
            return false;
        }
        if s.bar.menu_open() {
            if vk != VK_TAB.0 || mods.alt {
                return false;
            }
            s.focus = Some(s.bar.menu.button);
            s.bar.close_menu();
            self.refresh_zone();
            // Without a markup toolbar, let the capture bar handle Tab as usual.
            return self.toolbar_tab(mods.shift);
        }
        if s.markup.flyout.is_some() {
            return self.flyout_key(vk, mods);
        }
        if vk == VK_TAB.0 {
            return !mods.alt && self.toolbar_tab(mods.shift);
        }
        // Escape gives the selection its keys back from either bar.
        if vk == VK_ESCAPE.0 && s.focus.take().is_some() {
            self.redraw();
            return true;
        }
        let Some(id) = s.focus.filter(|&f| on_toolbar(s, f)) else {
            return false;
        };
        match vk {
            v if v == VK_DOWN.0 && mods.alt => self.open_flyout_by_key(id),
            v if v == VK_LEFT.0 || v == VK_RIGHT.0 => {
                if !mods.alt
                    && let Some(bar) = s.markup.shown_toolbar()
                {
                    s.focus = Some(bar.next_focus(Some(id), v == VK_LEFT.0));
                    self.redraw();
                }
            }
            v if v == VK_UP.0 || v == VK_DOWN.0 => {}
            v if v == VK_RETURN.0 || v == VK_SPACE.0 => self.press_toolbar(id),
            _ => return false,
        }
        true
    }

    /// Tab with the toolbar shown: the focus goes along the capture bar's controls, then the
    /// toolbar's, and round. False with no toolbar (the capture bar's own Tab) or while the
    /// bar is away.
    fn toolbar_tab(&mut self, backwards: bool) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if bar_away(s) {
            return false;
        }
        let Some(toolbar) = s.markup.shown_toolbar() else {
            return false;
        };
        let along: Vec<&Control> = s.bar.controls.iter().chain(&toolbar.controls).collect();
        let Some(to) = next_along(&along, s.focus, backwards) else {
            return false;
        };
        s.focus = Some(to);
        self.redraw();
        true
    }

    /// Toolbar button `id` pressed, by a key, as a click on it acts: a tool, Undo, Redo
    /// (Quick markup's), or Copy, Save as, Discard, the text tools and the Start button
    /// (the overlay's).
    pub(super) fn press_toolbar(&mut self, id: ControlId) {
        let Some(s) = &mut self.session else { return };
        match s.markup.click_toolbar(id, &self.layout) {
            Some(effect) => self.drawn(effect, true),
            None => self.activate(id),
        }
        self.focus_flyout(None);
        self.focus_off_disabled(id);
    }

    /// Alt+Down on focused toolbar button `id`: its flyout opens, the tool chosen first
    /// when it was not, its first item focused. A button without a flyout does nothing.
    fn open_flyout_by_key(&mut self, id: ControlId) {
        if !opens_flyout(id) {
            return;
        }
        self.press_toolbar(id);
        // That chose the tool: the next press opens its flyout.
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.markup.flyout.is_none())
        {
            self.press_toolbar(id);
        }
    }

    /// A key with a flyout open: the arrows (not on its slider: Left and Right step that,
    /// Home and End send it to its ends),
    /// Tab and Shift+Tab move the focus round its enabled items; Enter or Space picks the
    /// focused one, as a click on it does; Esc or Alt+Down closes it. True when used.
    fn flyout_key(&mut self, vk: u16, mods: Mods) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        let Some(f) = &s.markup.flyout else {
            return false;
        };
        if vk == VK_ESCAPE.0 || (mods.alt && (vk == VK_DOWN.0 || vk == VK_UP.0)) {
            s.markup.close_flyout();
            s.flyout_focus = None;
            self.redraw();
            return true;
        }
        let kind = f.kind;
        let slider = f.slider.map(|_| f.slider_id());
        let items: Vec<(ControlId, Rect)> = enabled(&f.controls).map(|c| (c.id, c.rect)).collect();
        let focus = s
            .flyout_focus
            .filter(|id| items.iter().any(|(c, _)| c == id));
        if focus.is_some() && focus == slider {
            let effect = match vk {
                v if v == VK_RIGHT.0 => Some(s.markup.step_slider(1, &self.layout)),
                v if v == VK_LEFT.0 => Some(s.markup.step_slider(-1, &self.layout)),
                v if v == VK_END.0 => Some(s.markup.slider_to_end(true, &self.layout)),
                v if v == VK_HOME.0 => Some(s.markup.slider_to_end(false, &self.layout)),
                _ => None,
            };
            if let Some(effect) = effect {
                self.drawn(effect, true);
                return true;
            }
        }
        let forward = vk == VK_DOWN.0 || vk == VK_RIGHT.0 || (vk == VK_TAB.0 && !mods.shift);
        let back = vk == VK_UP.0 || vk == VK_LEFT.0 || (vk == VK_TAB.0 && mods.shift);
        if forward || back {
            if mods.alt {
                return false;
            }
            let at = focus.and_then(|id| items.iter().position(|(c, _)| *c == id));
            let n = items.len();
            if n > 0 {
                let i = match (at, forward) {
                    (None, true) => 0,
                    (None, false) => n - 1,
                    (Some(i), true) => (i + 1) % n,
                    (Some(i), false) => (i + n - 1) % n,
                };
                s.flyout_focus = Some(items[i].0);
                self.redraw();
            }
            return true;
        }
        if vk != VK_RETURN.0 && vk != VK_SPACE.0 {
            return false;
        }
        let Some((id, r)) = focus.and_then(|id| items.into_iter().find(|(c, _)| *c == id)) else {
            return false;
        };
        self.pick_in_flyout(id, centre(r));
        self.focus_flyout(Some(discriminant(&kind)));
        true
    }

    /// Flyout item `id` picked by a key, as a click at `p` on it acts. The slider takes
    /// Left and Right instead.
    fn pick_in_flyout(&mut self, id: ControlId, p: Point) {
        let Some(s) = &mut self.session else { return };
        match id {
            ControlId::Thickness | ControlId::BlurStrength => {}
            ControlId::TextMenu(item) => {
                s.markup.close_flyout();
                self.text_menu_item(item);
            }
            ControlId::RemoveAllRedactions => {
                s.markup.close_flyout();
                self.edit_redactions(|_, doc, _| remove_all_redactions(doc).into());
            }
            _ => {
                let effect = s.markup.click_flyout(id, p, &self.layout);
                self.drawn(effect, true);
            }
        }
    }

    /// After a key acted: a flyout that opened (none was, or one of another kind, `before`)
    /// has its first enabled item focused; one that stayed keeps its focus while that item
    /// is still there. With none open, the focus is back on the toolbar's button.
    pub(super) fn focus_flyout(&mut self, before: Option<Discriminant<FlyoutKind>>) {
        let Some(s) = &mut self.session else { return };
        let Some(f) = &s.markup.flyout else {
            s.flyout_focus = None;
            return;
        };
        let keeps = before == Some(discriminant(&f.kind))
            && s.flyout_focus
                .is_some_and(|id| enabled(&f.controls).any(|c| c.id == id));
        if !keeps {
            s.flyout_focus = enabled(&f.controls).next().map(|c| c.id);
        }
        // The flyout hangs from its button: the focus goes back there when it closes.
        let owner = flyout_owner(f.kind);
        if on_toolbar(s, owner) {
            s.focus = Some(owner);
        }
        self.redraw();
    }

    /// Toolbar button `id`, focused, was pressed and is disabled now (Undo with nothing
    /// left to undo): the focus goes on to the toolbar's next enabled button (Redo, which
    /// the undo enabled), as WinUI moves the focus off a control that becomes disabled.
    fn focus_off_disabled(&mut self, id: ControlId) {
        let Some(s) = &mut self.session else { return };
        if s.focus != Some(id) {
            return;
        }
        let Some(bar) = s.markup.shown_toolbar() else {
            return;
        };
        if bar
            .controls
            .iter()
            .any(|c| c.id == id && c.state == ControlState::Disabled)
        {
            s.focus = Some(bar.next_focus(Some(id), false));
            self.redraw();
        }
    }

    /// A mouse press: the toolbar's keyboard focus (and its flyout's) goes; the capture
    /// bar's stays, as before.
    pub(super) fn drop_toolbar_focus(&mut self) {
        let Some(s) = &mut self.session else { return };
        s.flyout_focus = None;
        if s.focus.is_some_and(|f| !has(&s.bar, f)) {
            s.focus = None;
        }
    }
}
