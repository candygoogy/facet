//! The editor by keyboard (every control is reachable by
//! keyboard): Tab and the arrows walk the command row and the open flyout, Enter or Space
//! presses the focused button, the arrows move, turn and resize the selected shape and move
//! or resize the crop area, and the context-menu key opens the right-click menu. The focus
//! shows as the bars' Windows 11 focus ring.

use std::mem::{Discriminant, discriminant};

use snip_draw::{Effect, bounds};
use snip_geometry::{Point, PointF, Rect};
use snip_render::{Control, ControlId, ControlState, FlyoutKind};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};

use super::State;
use crate::editor::{ArrowMods, crop_key, drag_crop, shape_key};

fn is_arrow(vk: u16) -> bool {
    [VK_LEFT.0, VK_UP.0, VK_RIGHT.0, VK_DOWN.0].contains(&vk)
}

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

impl State {
    /// Keys that move the keyboard focus or act where it is, before the editor's own keys:
    /// in an open flyout, the arrows and Tab move the focus and Enter or Space picks the
    /// focused item; Tab and Shift+Tab walk the command row's buttons and, past either end,
    /// return to the picture; on a focused button the arrows move along the row and Enter
    /// or Space presses it; on the picture the arrows edit the selected shape or the crop
    /// area. True when the key was used.
    pub(super) fn focus_key(&mut self, vk: u16, mods: ArrowMods, repeat: bool) -> bool {
        // Ctrl goes with the arrows only (the larger step); Ctrl+Tab is not the editor's.
        if mods.ctrl && !is_arrow(vk) {
            return false;
        }
        if self.spot_keys(vk, mods, repeat) {
            return true;
        }
        if self.markup.flyout.is_some() {
            return self.flyout_key(vk, mods);
        }
        self.flyout_focus = None;
        if vk == VK_TAB.0 {
            if mods.alt {
                return false;
            }
            self.row_focus = self.row_tab(mods.shift);
            return true;
        }
        match self.row_focus.filter(|&id| self.row_has(id)) {
            Some(id) => self.row_key(id, vk),
            None => {
                self.row_focus = None;
                self.picture_key(vk, mods, repeat)
            }
        }
    }

    fn row_has(&self, id: ControlId) -> bool {
        self.markup
            .shown_toolbar()
            .is_some_and(|b| b.controls.iter().any(|c| c.id == id))
    }

    /// Where Tab (Shift+Tab, `backwards`) takes the row's focus: from the picture to the
    /// first button (the last), along the buttons, and from the last (the first) back to
    /// the picture, `None`.
    fn row_tab(&self, backwards: bool) -> Option<ControlId> {
        let bar = self.markup.shown_toolbar()?;
        enabled(&bar.controls).next()?;
        let Some(from) = self.row_focus.filter(|&id| self.row_has(id)) else {
            return Some(bar.next_focus(None, backwards));
        };
        let to = bar.next_focus(Some(from), backwards);
        let at = |id: ControlId| bar.controls.iter().position(|c| c.id == id);
        let wrapped = match (at(from), at(to)) {
            (Some(a), Some(b)) => (b <= a) != backwards || a == b,
            _ => true,
        };
        (!wrapped).then_some(to)
    }

    /// A key on the focused row button `id`: Left and Right move along the row, Enter and
    /// Space press the button, Up and Down do nothing.
    fn row_key(&mut self, id: ControlId, vk: u16) -> bool {
        match vk {
            v if v == VK_LEFT.0 || v == VK_RIGHT.0 => {
                if let Some(bar) = self.markup.shown_toolbar() {
                    self.row_focus = Some(bar.next_focus(Some(id), v == VK_LEFT.0));
                }
                true
            }
            v if v == VK_UP.0 || v == VK_DOWN.0 => true,
            v if v == VK_RETURN.0 || v == VK_SPACE.0 => {
                let before = self.markup.flyout.as_ref().map(|f| discriminant(&f.kind));
                self.click_toolbar(id, false);
                self.markup.refresh_toolbar();
                // The row turned into the crop bar or back: the focus goes to its first
                // button. A button the press disabled (Undo with nothing left to undo)
                // hands it on to the next enabled one, as WinUI moves the focus off a
                // control that becomes disabled.
                if !self.row_has(id) {
                    self.row_focus = self
                        .markup
                        .shown_toolbar()
                        .map(|b| b.next_focus(None, false));
                } else if let Some(bar) = self.markup.shown_toolbar()
                    && bar
                        .controls
                        .iter()
                        .any(|c| c.id == id && c.state == ControlState::Disabled)
                {
                    self.row_focus = Some(bar.next_focus(Some(id), false));
                }
                self.focus_flyout(before);
                true
            }
            _ => false,
        }
    }

    /// A key in the open flyout: Down, Right and Tab move the focus to the next enabled
    /// item, Up, Left and Shift+Tab to the one before (both wrap round); Enter and Space
    /// pick the focused one, as a click on it does. On the flyout's slider Left and Right
    /// step it instead and Home and End send it to its ends (as a slider's keys do), live
    /// as a drag; Enter and Space do nothing there.
    fn flyout_key(&mut self, vk: u16, mods: ArrowMods) -> bool {
        let Some(slider) = self
            .markup
            .flyout
            .as_ref()
            .map(|f| self.flyout_focus.filter(|&id| f.slider_for(id).is_some()))
        else {
            return false;
        };
        if slider.is_some() && self.flyout_focus == slider && self.slider_key(vk) {
            return true;
        }
        let Some(f) = &self.markup.flyout else {
            return false;
        };
        let items: Vec<(ControlId, Rect)> = enabled(&f.controls).map(|c| (c.id, c.rect)).collect();
        let at = self
            .flyout_focus
            .and_then(|id| items.iter().position(|(c, _)| *c == id));
        let n = items.len();
        let forward = vk == VK_DOWN.0 || vk == VK_RIGHT.0 || (vk == VK_TAB.0 && !mods.shift);
        let back = vk == VK_UP.0 || vk == VK_LEFT.0 || (vk == VK_TAB.0 && mods.shift);
        if forward || back {
            if n > 0 {
                let i = match (at, forward) {
                    (None, true) => 0,
                    (None, false) => n - 1,
                    (Some(i), true) => (i + 1) % n,
                    (Some(i), false) => (i + n - 1) % n,
                };
                self.flyout_focus = Some(items[i].0);
            }
            return true;
        }
        if vk != VK_RETURN.0 && vk != VK_SPACE.0 {
            return false;
        }
        let Some((id, r)) = at.map(|i| items[i]) else {
            return false;
        };
        let before = Some(discriminant(&f.kind));
        self.click_flyout(id, centre(r));
        self.markup.refresh_toolbar();
        self.focus_flyout(before);
        true
    }

    /// A key on the open flyout's focused slider: Left and Right step it, Home and End
    /// send it to its ends; the zoom slider zooms, the others set the tool's width or the
    /// blur's intensity. True when the key was the slider's.
    fn slider_key(&mut self, vk: u16) -> bool {
        let zoom = self
            .markup
            .flyout
            .as_ref()
            .is_some_and(|f| f.kind == FlyoutKind::Zoom);
        let step = match vk {
            v if v == VK_RIGHT.0 => Some(1),
            v if v == VK_LEFT.0 => Some(-1),
            _ => None,
        };
        let end = match vk {
            v if v == VK_END.0 => Some(true),
            v if v == VK_HOME.0 => Some(false),
            _ => None,
        };
        if let Some(id @ (ControlId::FrameItem(_) | ControlId::SpotItem(_))) = self.flyout_focus
            && let Some(s) = self.markup.flyout.as_ref().and_then(|f| f.slider_for(id))
        {
            let value = match (step, end) {
                (Some(n), _) => s.step(n),
                (_, Some(true)) => s.max,
                (_, Some(false)) => s.min,
                _ => return vk == VK_RETURN.0 || vk == VK_SPACE.0,
            };
            self.panel_value(id, value as u8);
            return true;
        }
        match (step, end, zoom) {
            (Some(n), _, true) => self.zoom_slider_step(n),
            (_, Some(end), true) => self.zoom_slider_end(end),
            (Some(n), _, false) => {
                let e = self.markup.step_slider(n, &self.layout);
                self.auto.note(e);
            }
            (_, Some(end), false) => {
                let e = self.markup.slider_to_end(end, &self.layout);
                self.auto.note(e);
            }
            // Enter and Space press nothing on a slider.
            _ => return vk == VK_RETURN.0 || vk == VK_SPACE.0,
        }
        true
    }

    /// After a key acted: a flyout that opened (none was, or another kind, `before`) has
    /// its first enabled item focused, as WinUI's menus opened by the keyboard; one that
    /// stayed keeps its focus while that item is still there.
    pub(super) fn focus_flyout(&mut self, before: Option<Discriminant<FlyoutKind>>) {
        let Some(f) = &self.markup.flyout else {
            self.flyout_focus = None;
            return;
        };
        let keeps = before == Some(discriminant(&f.kind))
            && self
                .flyout_focus
                .is_some_and(|id| enabled(&f.controls).any(|c| c.id == id));
        if !keeps {
            self.flyout_focus = enabled(&f.controls).next().map(|c| c.id);
        }
    }

    /// An arrow with the focus on the picture: while cropping, the crop area moves (with
    /// Shift its bottom-right corner) within the picture; else the selected shape moves,
    /// turns or resizes ([`shape_key`]), `repeat` (a key held) adding to the press's undo
    /// step.
    fn picture_key(&mut self, vk: u16, mods: ArrowMods, repeat: bool) -> bool {
        if let Some(crop) = self.crop {
            let Some((handle, dx, dy)) = crop_key(vk, mods) else {
                return false;
            };
            if self.crop_drag.is_none() {
                self.crop = Some(drag_crop(crop, handle, dx, dy, self.full()));
            }
            return true;
        }
        if self.pressing || self.markup.tools.selected().is_none() {
            return false;
        }
        let Some(edit) = shape_key(vk, mods) else {
            return false;
        };
        let e = self.markup.key_edit(edit, repeat);
        if e == Effect::Changed {
            self.markup.refresh_toolbar();
        }
        self.auto.note(e);
        true
    }

    /// The right-click menu's items as they stand.
    pub(super) fn context_kind(&self) -> FlyoutKind {
        let doc = &self.markup.doc;
        FlyoutKind::Context {
            delete: self.markup.tools.selected().is_some(),
            undo: doc.can_undo(),
            redo: doc.can_redo(),
        }
    }

    /// The context-menu key or Shift+F10: the right-click menu opens at the selected
    /// shape's centre, else at the middle of the picture as it shows, its first item
    /// focused (WM_CONTEXTMENU's "display the context menu at the location of the current
    /// selection").
    pub(super) fn context_menu_by_key(&mut self) {
        self.leave_spot();
        if self.pressing || self.crop.is_some() || self.markup.holds_tool() {
            return;
        }
        if self
            .markup
            .caption_menu_by_key(self.view(), &self.layout, None)
        {
            self.focus_flyout(None);
            return;
        }
        let canvas = self.canvas();
        let at = match self.markup.selected_object() {
            Some(o) => {
                let b = bounds(o);
                self.view().point(PointF {
                    x: (b.left + b.right) / 2.0,
                    y: (b.top + b.bottom) / 2.0,
                })
            }
            None => {
                let s = self.shown();
                PointF {
                    x: (s.left + s.right) / 2.0,
                    y: (s.top + s.bottom) / 2.0,
                }
            }
        };
        let x = (at.x.floor() as i32).clamp(canvas.left, (canvas.right - 1).max(canvas.left));
        let y = (at.y.floor() as i32).clamp(canvas.top, (canvas.bottom - 1).max(canvas.top));
        let anchor = Rect {
            left: x,
            top: y,
            right: x + 1,
            bottom: y + 1,
        };
        let kind = self.context_kind();
        self.markup.show_flyout(kind, anchor, &self.layout);
        self.focus_flyout(None);
    }
}
