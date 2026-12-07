//! Keyboard selection: in Rectangle mode, Enter with nothing selected starts a rectangle
//! ([`snip_geometry::Selection::start_keyboard`]); the arrows then move it, Shift+arrows
//! move its bottom-right corner, Ctrl makes either a 10 px step; Enter selects it, as a
//! release of the mouse does, and Esc leaves keyboard selection (a second Esc closes).
//!
//! Once a rectangle stands selected (released, no button held), the arrows move and resize
//! it the same way, entered without Enter: the pointer
//! stays still, the lens shows the corner they move, Enter captures as on any standing
//! selection, and Esc closes the overlay at once, as Snipping Tool's does (the two-step Esc
//! is keyboard selection's alone, started with Enter). A standing freeform shape does not
//! move: the arrows do nothing on it. Before the first press, and during a mouse drag, the
//! arrows nudge the pointer ([`super::nudge`]), as the press lands where it is. Only while no bar's button has the focus and no menu, flyout or picker is open.
//! Before all of these, with Quick markup on and a shape selected, the arrows edit that
//! shape as in the editor ([`crate::editor::shape_key`]: move, Shift resize, Alt turn, Ctrl
//! the larger step), except Alt+Down, which stays the mode drop-down's.

use snip_geometry::{Outcome, Region, SelKey};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RIGHT, VK_UP};

use super::loupe::KeyCorner;
use super::{Mods, State};
use crate::editor::{ArrowMods, shape_key};

/// An arrow's step during keyboard selection, in physical pixels.
// TODO: observe Snipping Tool's step size.
const STEP: i32 = 1;
/// Ctrl+arrow's.
const CTRL_STEP: i32 = 10;

impl State {
    /// An arrow with Quick markup on and a shape selected (no button held, no bar's button
    /// focused, no menu, flyout or picker open): the shape moves, resizes or turns, and
    /// true; false when the arrow is not the shape's. Each press is its own undo step: the
    /// overlay's keys carry no repeat flag.
    pub(super) fn shape_arrow(&mut self, vk: u16, mods: Mods) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.video
            || !s.keeps_selection()
            || s.press.is_some()
            || s.focus.is_some()
            || s.picker.is_some()
            || s.bar.menu_open()
            || s.markup.flyout.is_some()
            || s.markup.tools.selected().is_none()
        {
            return false;
        }
        let Mods { ctrl, shift, alt } = mods;
        // Alt+Down stays the mode drop-down's (one meaning per key): Alt turns the shape
        // with the other arrows only.
        if alt && vk == VK_DOWN.0 {
            return false;
        }
        let Some(edit) = shape_key(vk, ArrowMods { ctrl, shift, alt }) else {
            return false;
        };
        let effect = s.markup.key_edit(edit, false);
        self.drawn(effect, false);
        true
    }

    /// Enter with nothing selected, nothing pressed and no bar's button focused: keyboard
    /// selection starts (Rectangle mode only), and true; false when it does not.
    pub(super) fn start_keyboard_selection(&mut self) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.press.is_some() || s.focus.is_some() || s.picker.is_some() {
            return false;
        }
        let outcome = s.selection.start_keyboard();
        if outcome == Outcome::None {
            return false;
        }
        self.apply(outcome);
        true
    }

    /// Whether the arrows move a rectangle now ([`snip_geometry::Selection::arrow_rect`]):
    /// keyboard selection's, or a standing one with no button held; no bar's button
    /// focused, no menu or flyout open.
    pub(super) fn keyboard_selection_has_arrows(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.selection.arrow_rect().is_some()
                && s.press.is_none()
                && s.focus.is_none()
                && !s.bar.menu_open()
                && s.markup.flyout.is_none()
                && s.picker.is_none()
        })
    }

    /// Whether a freeform shape stands selected with no button held, no bar's button
    /// focused and no menu, flyout or picker open: the arrows then do nothing.
    pub(super) fn freeform_stands(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            matches!(s.selection.region(), Some(Region::Path(_)))
                && s.press.is_none()
                && s.focus.is_none()
                && !s.bar.menu_open()
                && s.markup.flyout.is_none()
                && s.picker.is_none()
        })
    }

    /// An arrow key `vk` during keyboard selection, or on a standing rectangle: the
    /// rectangle moves (resizes with `shift`) by one pixel, ten with `ctrl`; true when `vk`
    /// is an arrow.
    pub(super) fn keyboard_selection_arrow(&mut self, vk: u16, ctrl: bool, shift: bool) -> bool {
        let step = if ctrl { CTRL_STEP } else { STEP };
        let (dx, dy) = match vk {
            v if v == VK_LEFT.0 => (-step, 0),
            v if v == VK_RIGHT.0 => (step, 0),
            v if v == VK_UP.0 => (0, -step),
            v if v == VK_DOWN.0 => (0, step),
            _ => return false,
        };
        let Some(s) = &mut self.session else {
            return false;
        };
        let outcome = s.selection.keyboard_step(dx, dy, shift);
        // The lens shows the corner the arrows move, a moment after each key.
        s.keyboard_corner = if shift {
            KeyCorner::BottomRight
        } else {
            KeyCorner::TopLeft
        };
        if outcome != Outcome::None {
            self.apply(outcome);
        }
        self.lens_nudged(None);
        true
    }

    /// Enter (`confirm`) or Esc during keyboard selection: selects its rectangle, as a
    /// release does (with Quick markup off the capture goes out), or leaves keyboard
    /// selection with the overlay open. False when keyboard selection does not run.
    pub(super) fn end_keyboard_selection(&mut self, confirm: bool) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if s.selection.keyboard_rect().is_none() {
            return false;
        }
        let key = if confirm {
            SelKey::Confirm
        } else {
            SelKey::Escape
        };
        let outcome = s.selection.on_key(key);
        self.apply(outcome);
        true
    }
}
