//! The overlay's side of Narrator ([`crate::uia`]): it answers UI Automation's
//! `WM_GETOBJECT`, keeps the provider's model in step with the bars, the focus and the
//! selection once a client has asked, and does what a provider asks (Invoke, Toggle,
//! Expand, Collapse, SetFocus) as the keys on the focused control do.

use std::time::Instant;

use snip_geometry::{Mode, Region, Selection};
use snip_render::{ControlId, MenuKey};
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
                    // The toolbar waits unseen while the colour picker is open.
                    toolbar: s.markup.shown_toolbar().filter(|_| !s.is_picker()),
                    focus: s.focus,
                    window,
                };
                let mut tree = tree(&inputs);
                if !s.bar.menu_open()
                    && !s.is_picker()
                    && let Some(f) = &s.markup.flyout
                {
                    tree.flyout(f, s.flyout_focus);
                }
                View {
                    tree,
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
        self.hide_key_tips();
        let Some(s) = &mut self.session else { return };
        // A drop-down handles Enter before the focused button. Dismiss it when a client
        // moves elsewhere, or expanding More tools would pick the highlighted mode.
        if s.bar.menu_open()
            && !matches!(key, Key::Control(Group::Menu, _))
            && key != Key::Control(Group::Bar, s.bar.menu.button)
        {
            if act == Act::Collapse {
                return;
            }
            s.bar.close_menu();
        }
        // The toolbar's flyout takes Enter before the focused button too: the focus moved
        // elsewhere closes it, or Enter there would pick the flyout's item.
        if let Key::Control(Group::Bar | Group::Toolbar, id) = key
            && act != Act::Collapse
            && let Some(f) = &s.markup.flyout
            && crate::markup::flyout_owner(f.kind) != id
        {
            s.markup.close_flyout();
            s.flyout_focus = None;
        }
        match key {
            Key::Control(Group::Menu, id) => {
                if !s.bar.menu_open() {
                    return;
                }
                s.focus = Some(s.bar.menu.button);
                s.bar.menu.highlight = Some(id);
                if act == Act::Press {
                    let response = s.bar.key(s.focus, MenuKey::Enter);
                    self.respond(response);
                } else {
                    self.redraw();
                }
            }
            // While the capture bar is away its buttons take nothing, as with keys.
            Key::Control(Group::Bar, _) if bar_away(s) => {}
            Key::Control(Group::Toolbar, _) if s.is_picker() => {}
            Key::Control(Group::Bar, id) if s.bar.is_dropdown(id) => {
                let open = s.bar.menu_open();
                let key = match act {
                    Act::Focus => None,
                    Act::Expand if !open => Some(MenuKey::Enter),
                    Act::Collapse | Act::Press | Act::Toggle if open => Some(MenuKey::Escape),
                    Act::Press | Act::Toggle => Some(MenuKey::Enter),
                    Act::Expand | Act::Collapse => return,
                };
                s.focus = Some(id);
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
                } else if matches!(act, Act::Press | Act::Toggle) {
                    self.activate(id);
                }
            }
            Key::Control(Group::Toolbar, id) => {
                if act == Act::Focus {
                    s.focus = Some(id);
                    self.redraw();
                } else if matches!(act, Act::Press | Act::Toggle) {
                    self.press_toolbar(id);
                } else if id == ControlId::RedactOptions {
                    let open = s
                        .markup
                        .flyout
                        .as_ref()
                        .is_some_and(|f| crate::markup::flyout_owner(f.kind) == id);
                    if open != (act == Act::Expand) {
                        s.focus = Some(id);
                        self.press_toolbar(id);
                    }
                }
            }
            Key::Control(Group::Question(_), _) | Key::Bar(_) | Key::Window(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use snip_capture::Frozen;
    use snip_geometry::{Bitmap, Layout, Monitor, MonitorId, Rect};
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_TAB};

    use super::super::{Mods, Overlay};
    use super::*;

    fn overlay() -> Overlay {
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        };
        let layout = Layout::new(vec![Monitor {
            id: MonitorId(1),
            bounds,
            scale_percent: 100,
            hdr: false,
        }])
        .unwrap();
        let mut overlay = Overlay::prepare(&layout).unwrap();
        overlay.hide_for_tests();
        let frozen = Frozen::from_pictures(
            &overlay.device().unwrap(),
            &layout,
            &[Bitmap::new(bounds.size())],
        )
        .unwrap();
        overlay
            .show(frozen, Vec::new(), Mode::Rectangle, true)
            .unwrap();
        overlay
    }

    // Populate the model without a live UIA client or events.
    fn act(state: &mut State, action: Act, group: Group, id: ControlId) {
        let s = state.session.as_ref().unwrap();
        let mut tree = tree(&Inputs {
            bar: Some(&s.bar),
            toolbar: s.markup.shown_toolbar(),
            video: false,
            focus: s.focus,
            window: None,
        });
        if let Some(f) = &s.markup.flyout {
            tree.flyout(f, s.flyout_focus);
        }
        let uid = Key::Control(group, id).uid();
        let target = &tree.elements[tree.by_uid(uid).unwrap()];
        if id == ControlId::RedactOptions {
            assert_eq!(target.expanded, Some(s.markup.flyout.is_some()));
        }
        state.uia.update(
            View {
                tree,
                windows: vec![],
                size: None,
                keyboard: false,
                video: Some(false),
            },
            Instant::now(),
            false,
        );
        state.uia_act(action, uid);
    }

    #[test]
    fn accessibility_focus_and_expand_never_invoke_a_menu_item() {
        let overlay = overlay();
        let mut state = overlay.state.borrow_mut();
        act(&mut state, Act::Expand, Group::Bar, ControlId::ModeMenu);
        act(&mut state, Act::Focus, Group::Menu, ControlId::ModeFreeform);
        let bar = &state.session.as_ref().unwrap().bar;
        assert!(bar.menu_open());
        assert_eq!(bar.menu.highlight, Some(ControlId::ModeFreeform));
        assert_eq!(bar.mode, Mode::Rectangle);
        act(&mut state, Act::Expand, Group::Bar, ControlId::MoreTools);
        let bar = &state.session.as_ref().unwrap().bar;
        assert!(bar.menu_open());
        assert_eq!(bar.menu.button, ControlId::MoreTools);
        assert_eq!(bar.mode, Mode::Rectangle);
        act(&mut state, Act::Expand, Group::Bar, ControlId::ModeMenu);
        act(&mut state, Act::Press, Group::Menu, ControlId::ModeFreeform);
        let bar = &state.session.as_ref().unwrap().bar;
        assert!(!bar.menu_open());
        assert_eq!(bar.mode, Mode::Freeform);
    }

    #[test]
    fn accessibility_tab_leaves_menu_and_escape_returns_to_selection() {
        let mut overlay = overlay();
        for key in [VK_TAB, VK_RETURN, VK_TAB] {
            assert!(overlay.press_for_tests(key.0));
        }
        {
            let state = overlay.state.borrow();
            let s = state.session.as_ref().unwrap();
            assert!(!s.bar.menu_open());
            assert_eq!(
                s.focus,
                Some(s.bar.next_focus(Some(ControlId::ModeMenu), false))
            );
        }
        assert!(overlay.press_for_tests(VK_ESCAPE.0));
        assert!(overlay.is_open());
        assert!(overlay.press_for_tests(VK_RETURN.0));
        assert!(overlay.keyboard_selecting());
    }

    #[test]
    fn accessibility_redact_options_expand_and_collapse_are_idempotent() {
        let mut overlay = overlay();
        assert!(overlay.press_for_tests(VK_RETURN.0));
        assert!(overlay.press_for_tests(VK_RETURN.0));
        let mut state = overlay.state.borrow_mut();
        state
            .session
            .as_mut()
            .unwrap()
            .markup
            .set_text_tools(snip_render::TextTools::On);
        for action in [Act::Expand, Act::Expand, Act::Collapse, Act::Collapse] {
            act(&mut state, action, Group::Toolbar, ControlId::RedactOptions);
            let s = state.session.as_ref().unwrap();
            assert_eq!(s.markup.flyout.is_some(), action == Act::Expand);
            assert_eq!(s.flyout_focus.is_some(), action == Act::Expand);
        }
    }

    #[test]
    fn accessibility_access_key_enters_flyout_and_returns_to_its_owner() {
        let mut overlay = overlay();
        assert!(overlay.press_for_tests(VK_RETURN.0));
        assert!(overlay.press_for_tests(VK_RETURN.0));
        let mut state = overlay.state.borrow_mut();
        let alt = Mods {
            ctrl: false,
            shift: false,
            alt: true,
        };
        for _ in 0..2 {
            assert!(state.on_key(u16::from(b'B'), alt));
        }
        let s = state.session.as_ref().unwrap();
        assert_eq!(s.flyout_focus, Some(ControlId::Swatch(0)));
        assert_eq!(s.focus, Some(ControlId::Pen));
        assert!(state.on_key(VK_ESCAPE.0, Mods { alt: false, ..alt }));
        let s = state.session.as_ref().unwrap();
        assert!(s.markup.flyout.is_none());
        assert_eq!(s.focus, Some(ControlId::Pen));
    }
}
