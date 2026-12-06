//! Arrow keys nudge the pointer as ShareX
//! does: in Rectangle and Freeform modes an arrow moves the real pointer by one physical
//! pixel, Shift+arrow by ten, before the press (to place the starting point) and during a
//! drag (the moving corner follows), with Ctrl held too. The selection and the size pill
//! follow through the pointer's own path: Windows sends the move; the lens while selecting
//! shows at once and stays a moment after the last key ([`State::lens_nudged`]). Only while
//! no bar, menu or flyout has the keys; Window and Full screen modes keep the arrows as they
//! were. Once a selection stands, the arrows are no longer the pointer's: they move the
//! selection (`keyboard.rs`).

use snip_geometry::{Layout, Mode, Point};
use tracing::info;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_LEFT, VK_RIGHT, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;

use super::{Press, State};

/// An arrow's nudge, in physical pixels.
const STEP: i32 = 1;
/// Shift+arrow's.
const SHIFT_STEP: i32 = 10;

impl State {
    /// An arrow key `vk` (`shift` held): the pointer moves, and true; false when the arrow
    /// is not the pointer's here (not an arrow, the wrong mode, a bar's focus, its menu or
    /// a flyout open, the colour picker, a stroke under way, or no pointer to read).
    pub(super) fn nudge(&mut self, vk: u16, shift: bool) -> bool {
        let step = if shift { SHIFT_STEP } else { STEP };
        let (dx, dy) = match vk {
            v if v == VK_LEFT.0 => (-step, 0),
            v if v == VK_RIGHT.0 => (step, 0),
            v if v == VK_UP.0 => (0, -step),
            v if v == VK_DOWN.0 => (0, step),
            _ => return false,
        };
        let Some(s) = &self.session else { return false };
        if !matches!(s.selection.mode(), Mode::Rectangle | Mode::Freeform)
            || s.picker.is_some()
            || s.focus.is_some()
            || s.bar.menu_open()
            || s.markup.flyout.is_some()
            || !matches!(s.press, None | Some(Press::Selection))
        {
            return false;
        }
        let Some(from) = (self.pointer_now)() else {
            return false;
        };
        let to = nudge_target(from, dx, dy, &self.layout);
        // While slow, the pin moves first: the clip would hold the pointer back.
        self.slow_pointer_moved(to);
        if to != from {
            (self.move_cursor)(to);
        }
        // Arrow nudges suppress magnetic snapping until the mouse moves 3 DIP.
        self.magnetic_nudged(to);
        // The lens shows at once, and stays a moment after the last key.
        self.lens_nudged(Some(to));
        true
    }
}

/// Where a nudge of `dx`, `dy` takes the pointer at `from`: there when a monitor of the
/// overlay shows it, else the nearest pixel of the monitor it is on (its edge stops it).
pub(super) fn nudge_target(from: Point, dx: i32, dy: i32, layout: &Layout) -> Point {
    let to = Point {
        x: from.x.saturating_add(dx),
        y: from.y.saturating_add(dy),
    };
    if layout.monitor_at(to).is_some() {
        return to;
    }
    let b = layout.nearest(from).bounds;
    Point {
        x: to.x.min(b.right.saturating_sub(1)).max(b.left),
        y: to.y.min(b.bottom.saturating_sub(1)).max(b.top),
    }
}

/// Moves the real pointer to `p` (physical screen pixels: Facet is per-monitor DPI aware),
/// for [`State::move_cursor`]. Windows then sends the move to the window under it.
pub(super) fn move_cursor(p: Point) {
    // SAFETY: plain values.
    if let Err(e) = unsafe { SetCursorPos(p.x, p.y) } {
        info!("overlay: the pointer could not be nudged: {e}");
    }
}
