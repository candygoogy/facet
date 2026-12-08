//! The overlay's side of Narrator ([`crate::uia`]): it answers UI Automation's
//! `WM_GETOBJECT`, keeps the provider's model in step with the bars, the focus and the
//! selection once a client has asked, and does what a provider asks (Invoke, Toggle,
//! Expand, Collapse, SetFocus) as the keys on the focused control do.

use std::time::Instant;

use snip_geometry::{Mode, Region, Selection};
use snip_render::MenuKey;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

use super::misclick::bar_away;
use super::{Press, State};
use crate::uia::{Act, Group, Inputs, Key, SelSize, View, tree};

/// The selection's size as announced: the rectangle's (as its size label shows it), or the
/// freeform shape's bounds. Only Rectangle and Freeform modes announce it.
pub(super) fn selection_size(sel: &Selection) -> Option<SelSize> {
    match sel.mode() {
        Mode::Freeform => sel.freeform_bounds().map(|r| SelSize {
            width: r.width(),
            height: r.height(),
            freeform: true,
        }),
        Mode::Rectangle => sel
            .region()
            .and_then(|r| match r {
                Region::Rect(r) => Some(*r),
                Region::Path(_) => None,
            })
            .or_else(|| sel.dragging_rect())
            .map(|r| SelSize {
                width: r.width(),
                height: r.height(),
                freeform: false,
            }),
        Mode::Window | Mode::FullScreen => None,
    }
}

impl State {
    /// A `WM_GETOBJECT`: UI Automation's root for this window, the model made first. `None`
    /// for other object ids (MSAA's, left to Windows).
    pub(super) fn uia_object(&mut self, hwnd: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if !self.uia.asked(hwnd, lp) {
            return None;
        }
        self.sync_uia(false);
        Some(self.uia.answer(hwnd, wp, lp))
    }

    /// Brings the provider's model up to date and raises what changed (`settle`: a drag or
    /// a key just ended, the size held back is said). Nothing until a client has asked, and
    /// nothing once no client listens.
    pub(super) fn sync_uia(&mut self, settle: bool) {
        if !self.uia.served() {
            return;
        }
        // Only while a client listens (asked at most once a second): a program that asked
        // once and left costs nothing.
        if !self.uia.keep(Instant::now(), self.session.is_some()) {
            return;
        }
        let windows = self
            .windows
            .iter()
            .map(|w| (w.hwnd.0 as isize, w.monitor.bounds))
            .collect();
        let view = match &self.session {
            Some(s) => {
                let window = (s.selection.mode() == Mode::Window)
                    .then(|| s.selection.hover_window())
                    .flatten();
                let inputs = Inputs {
                    bar: (!bar_away(s)).then_some(&s.bar),
                    video: s.is_recording(),
                    toolbar: s.markup.shown_toolbar(),
                    focus: s.focus,
                    window,
                };
                View {
                    tree: tree(&inputs),
                    windows,
                    size: selection_size(&s.selection),
                    keyboard: s.selection.keyboard_rect().is_some(),
                    video: Some(s.is_recording()),
                }
            }
            None => View {
                tree: Default::default(),
                windows,
                size: None,
                keyboard: false,
                video: None,
            },
        };
        self.uia.update(view, Instant::now(), settle);
    }

    /// Lightweight UIA update on `WM_MOUSEMOVE`: avoids rebuilding the UIA element tree on
    /// every pointer packet while keeping the 500 ms drag-size announcement and Window-mode
    /// highlight focus announcements working when a client listens.
    pub(super) fn sync_uia_move(&mut self) {
        if !self.uia.served() {
            return;
        }
        let now = Instant::now();
        if !self.uia.keep(now, self.session.is_some()) {
            return;
        }
        let Some(s) = &self.session else { return };
        if s.press == Some(Press::Selection) {
            self.uia.update_size(selection_size(&s.selection), now);
        } else if s.selection.mode() == Mode::Window
            && s.selection.hover_window().map(|w| w.id) != self.uia.focused_window_id()
        {
            self.sync_uia(false);
        }
    }

    /// A provider's [`crate::uia::WM_UIA_ACT`]: `act` on the element `uid` names, as a key
    /// on that control acts.
    pub(super) fn uia_act(&mut self, act: Act, uid: i32) {
        let Some(key) = self.uia.key_of(uid) else {
            return;
        };
        let Some(s) = &mut self.session else { return };
        match key {
            Key::Control(Group::Menu, id) => {
                if s.bar.menu_open() {
                    s.bar.menu.highlight = Some(id);
                    let response = s.bar.key(s.focus, MenuKey::Enter);
                    self.respond(response);
                }
            }
            // While the capture bar is away its buttons take nothing, as with keys.
            Key::Control(Group::Bar, _) if bar_away(s) => {}
            Key::Control(Group::Bar, id) if s.bar.is_dropdown(id) => {
                s.focus = Some(id);
                let open = s.bar.menu_open() && s.bar.menu.button == id;
                let key = match act {
                    Act::Focus => None,
                    Act::Expand if !open => Some(MenuKey::Enter),
                    Act::Collapse if open => Some(MenuKey::Escape),
                    Act::Press if open => Some(MenuKey::Escape),
                    Act::Press => Some(MenuKey::Enter),
                    Act::Expand | Act::Collapse => None,
                };
                match key {
                    Some(k) => {
                        let response = s.bar.key(Some(id), k);
                        self.respond(response);
                    }
                    None => self.redraw(),
                }
            }
            Key::Control(Group::Bar, id) => {
                if act == Act::Focus {
                    s.focus = Some(id);
                    self.redraw();
                } else if act == Act::Press {
                    self.activate(id);
                }
            }
            Key::Control(Group::Toolbar, id) => {
                if act == Act::Focus {
                    s.focus = Some(id);
                    self.redraw();
                } else if act == Act::Press {
                    self.press_toolbar(id);
                }
            }
            Key::Bar(_) | Key::Window(_) => {}
        }
    }
}
