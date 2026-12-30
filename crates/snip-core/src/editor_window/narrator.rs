//! An editor supplies a provider only after a UI Automation request. Its
//! elements use the same commands and slider ranges as keyboard and pointer.
use super::*;
use crate::uia::{self, Act, Group, Key};

impl State {
    pub(super) fn automation_object(&mut self, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if !self
            .automation
            .get_or_insert_with(Default::default)
            .asked(self.hwnd, lp)
        {
            return None;
        }
        self.sync_automation();
        Some(self.automation.as_ref()?.answer(self.hwnd, wp, lp))
    }

    pub(super) fn sync_automation(&mut self) {
        let now = Instant::now();
        if !self
            .automation
            .as_mut()
            .is_some_and(|a| a.served() && a.keep(now, true))
        {
            return;
        }
        let origin = self.to_screen(Point { x: 0, y: 0 });
        let toolbar = self.markup.shown_toolbar();
        let mut tree = uia::tree(&uia::Inputs {
            bar: None,
            toolbar,
            focus: self.row_focus,
            video: false,
            window: None,
        });
        if let Some(bar) = toolbar {
            tree.editor(bar, self.markup.flyout.as_ref(), self.flyout_focus, origin);
        }
        let view = uia::View {
            tree,
            windows: vec![(
                self.hwnd.0 as isize,
                self.client_rect().translate(origin.x, origin.y),
            )],
            size: None,
            keyboard: false,
            video: None,
        };
        if let Some(a) = &mut self.automation {
            a.update(view, now, false);
        }
    }

    pub(super) fn automation_act(&mut self, action: usize, uid: i32) {
        let Some(Key::Control(Group::Toolbar, id)) =
            self.automation.as_ref().and_then(|a| a.key_of(uid))
        else {
            return;
        };
        let act = Act::of(action);
        if matches!(id, ControlId::FrameItem(_) | ControlId::SpotItem(_)) {
            let Some(f) = &self.markup.flyout else { return };
            let Some(c) = f
                .controls
                .iter()
                .find(|c| c.id == id && c.state != ControlState::Disabled)
            else {
                return;
            };
            let r = c.rect;
            let slider = f.slider_for(id);
            self.row_focus = Some(crate::markup::flyout_owner(f.kind));
            self.spot_cancel();
            self.flyout_focus = Some(id);
            if let Some(s) = slider {
                if let Some(n) = action.checked_sub(uia::SET_RANGE)
                    && (s.min as usize..=s.max as usize).contains(&n)
                {
                    self.panel_value(id, n as u8);
                }
            } else if matches!(act, Some(Act::Press | Act::Toggle)) {
                self.click_flyout(
                    id,
                    Point {
                        x: (r.left + r.right) / 2,
                        y: (r.top + r.bottom) / 2,
                    },
                );
            }
            return;
        }
        let Some(act) = act else { return };
        if !self.markup.shown_toolbar().is_some_and(|b| {
            b.controls
                .iter()
                .any(|c| c.id == id && c.state != ControlState::Disabled)
        }) {
            return;
        }
        let open = self
            .markup
            .flyout
            .as_ref()
            .is_some_and(|f| crate::markup::flyout_owner(f.kind) == id);
        self.row_focus = Some(id);
        let invoke = matches!(act, Act::Press | Act::Toggle) || (act == Act::Expand && !open);
        // Let the invoked command settle the light before closing its panel.
        if (!open || act == Act::Collapse) && !(invoke && self.spotting()) {
            self.leave_spot();
            self.markup.close_flyout();
            self.flyout_focus = None;
        }
        if invoke {
            if id == ControlId::Frame && act == Act::Expand {
                // Expanding the options must not edit an unframed picture.
                self.expand_frame();
                self.markup.refresh_toolbar();
                self.focus_flyout(None);
            } else if id == ControlId::Frame && act == Act::Toggle {
                // Toggle switches the frame itself on and off without toggling options.
                self.toggle_frame();
                self.markup.refresh_toolbar();
            } else {
                self.click_toolbar(id, false);
                self.markup.refresh_toolbar();
                self.focus_flyout(None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uia::Role;
    use snip_render::{FrameItem, FramePanel, FrameSlider, RecordAction, TextTools, ToolbarKind};
    #[test]
    fn frame_provider_tracks_switch_range_focus_and_negative_monitor_origin() {
        let mut bar = snip_render::markup_toolbar(
            ToolbarKind::Editor,
            150,
            Tool::Select,
            &default_style(),
            true,
            false,
            TextTools::Off,
            RecordAction::Hidden,
        );
        let owner = ControlId::Frame;
        let frame = bar.controls.iter_mut().find(|c| c.id == owner).unwrap();
        frame.state = ControlState::Checked;
        let anchor = frame.rect;
        let panel = FramePanel {
            on: true,
            look: 3,
            blur: 17,
            shape: [52, 12, 55, 1],
            ..FramePanel::default()
        };
        let fly = snip_render::flyout(
            FlyoutKind::Frame(panel),
            anchor,
            Rect {
                left: 0,
                top: 0,
                right: 1620,
                bottom: 900,
            },
            150,
            &default_style(),
        );
        let id = ControlId::FrameItem(FrameItem::Slider(FrameSlider::Blur));
        let mut tree = uia::tree(&uia::Inputs {
            bar: None,
            toolbar: Some(&bar),
            video: false,
            focus: Some(owner),
            window: None,
        });
        let button = tree.find(Key::Control(Group::Toolbar, owner)).unwrap();
        assert_eq!(tree.elements[button].checked, Some(true));
        assert_eq!(tree.elements[button].expanded, Some(false));
        tree.editor(&bar, Some(&fly), Some(id), Point { x: -1680, y: 24 });
        let find = |id| tree.find(Key::Control(Group::Toolbar, id)).unwrap();
        let slider = &tree.elements[find(id)];
        assert_eq!(slider.role, Role::Slider(17, 100, 0));
        assert_eq!(slider.parent, Some(find(owner)));
        assert_eq!(tree.focus, Some(find(id)));
        assert_eq!(tree.elements[find(owner)].expanded, Some(true));
        let toggle = ControlId::FrameItem(FrameItem::Toggle);
        assert_eq!(tree.elements[find(toggle)].checked, Some(true));
        assert_eq!(
            slider.rect,
            fly.controls
                .iter()
                .find(|c| c.id == id)
                .unwrap()
                .rect
                .translate(-1680, 24)
        );
    }

    #[test]
    fn spotlight_both_ranges_and_clear_are_children_of_the_tool() {
        use snip_render::{SpotItem, SpotPanel};
        let bar = snip_render::markup_toolbar(
            ToolbarKind::Editor,
            150,
            Tool::Select,
            &default_style(),
            true,
            false,
            TextTools::Off,
            RecordAction::Hidden,
        );
        let anchor = bar
            .controls
            .iter()
            .find(|c| c.id == ControlId::Spotlight)
            .unwrap()
            .rect;
        let panel = SpotPanel {
            label: "Area",
            size: Size { w: 100, h: 50 },
            count: 1,
            parts: false,
            steps: [false; 2],
            dim: 60,
            blur: 0,
        };
        let fly = snip_render::flyout(
            FlyoutKind::Spotlight(panel),
            anchor,
            Rect {
                left: 0,
                top: 0,
                right: 1620,
                bottom: 900,
            },
            150,
            &default_style(),
        );
        let mut tree = uia::tree(&uia::Inputs {
            bar: None,
            toolbar: Some(&bar),
            focus: None,
            video: false,
            window: None,
        });
        let key = |id| Key::Control(Group::Toolbar, ControlId::SpotItem(id));
        tree.editor(
            &bar,
            Some(&fly),
            Some(ControlId::SpotItem(SpotItem::Dim)),
            Point::default(),
        );
        let dim = tree.find(key(SpotItem::Dim)).unwrap();
        assert_eq!(tree.focus, Some(dim));
        assert_eq!(tree.elements[dim].role, Role::Slider(60, 90, 20));
        assert_eq!(
            tree.elements[tree.find(key(SpotItem::Blur)).unwrap()].role,
            Role::Slider(0, 100, 0)
        );
        assert!(tree.find(key(SpotItem::Clear)).is_some());
    }

    #[test]
    fn frame_uia_toggle_switches_frame_on_and_off_without_affecting_press_or_expand() {
        use windows::Win32::UI::Accessibility::{
            ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded, ToggleState_Off,
            ToggleState_On,
        };
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};

        let e = super::super::spotlight::tests::editor();
        let mut s = e.state.borrow_mut();
        s.client = Size { w: 1400, h: 800 };
        s.relayout();
        let hwnd = s.hwnd;
        let sync = |s: &mut State| {
            let origin = s.to_screen(Point { x: 0, y: 0 });
            let toolbar = s.markup.shown_toolbar();
            let mut tree = uia::tree(&uia::Inputs {
                bar: None,
                toolbar,
                focus: s.row_focus,
                video: false,
                window: None,
            });
            if let Some(bar) = toolbar {
                tree.editor(bar, s.markup.flyout.as_ref(), s.flyout_focus, origin);
            }
            let bounds = s.client_rect().translate(origin.x, origin.y);
            s.automation.get_or_insert_with(Default::default).update(
                uia::View {
                    tree,
                    windows: vec![(hwnd.0 as isize, bounds)],
                    size: None,
                    keyboard: false,
                    video: None,
                },
                Instant::now(),
                false,
            );
        };
        let drain_act = |s: &mut State| {
            let mut msg = MSG::default();
            // SAFETY: thread queue peek for our own hidden test window.
            let got = unsafe {
                PeekMessageW(
                    &mut msg,
                    Some(hwnd),
                    uia::WM_UIA_ACT,
                    uia::WM_UIA_ACT,
                    PM_REMOVE,
                )
            }
            .as_bool();
            assert!(got, "expected WM_UIA_ACT from provider call");
            s.automation_act(msg.wParam.0, msg.lParam.0 as i32);
            sync(s);
        };

        sync(&mut s);
        let frame_uid = Key::Control(Group::Toolbar, ControlId::Frame).uid();
        let toggle = s
            .automation
            .as_ref()
            .unwrap()
            .toggle_provider(hwnd, frame_uid);
        let expand = s
            .automation
            .as_ref()
            .unwrap()
            .expand_collapse_provider(hwnd, frame_uid);

        // SAFETY: live provider for the test window's model.
        unsafe {
            assert_eq!(toggle.ToggleState().unwrap(), ToggleState_Off);
            assert_eq!(
                expand.ExpandCollapseState().unwrap(),
                ExpandCollapseState_Collapsed
            );
            toggle.Toggle().unwrap();
        }
        drain_act(&mut s);
        assert!(s.markup.doc.frame().is_some());
        assert!(s.markup.flyout.is_none());
        // SAFETY: live provider for the test window's model.
        unsafe {
            assert_eq!(toggle.ToggleState().unwrap(), ToggleState_On);
            assert_eq!(
                expand.ExpandCollapseState().unwrap(),
                ExpandCollapseState_Collapsed
            );
            toggle.Toggle().unwrap();
        }
        drain_act(&mut s);
        assert!(
            s.markup.doc.frame().is_none(),
            "second UIA Toggle must turn the frame off"
        );
        assert!(s.markup.flyout.is_none());
        // Expand opens options without adding a frame; Toggle works while expanded too.
        // SAFETY: live provider for the test window's model.
        unsafe {
            assert_eq!(toggle.ToggleState().unwrap(), ToggleState_Off);
            assert_eq!(
                expand.ExpandCollapseState().unwrap(),
                ExpandCollapseState_Collapsed
            );
            expand.Expand().unwrap();
        }
        drain_act(&mut s);
        assert!(s.markup.doc.frame().is_none());
        assert!(s.markup.flyout.is_some());
        // Toggle the switch inside the panel via UIA Toggle too.
        let panel_toggle_uid =
            Key::Control(Group::Toolbar, ControlId::FrameItem(FrameItem::Toggle)).uid();
        let panel_toggle = s
            .automation
            .as_ref()
            .unwrap()
            .toggle_provider(hwnd, panel_toggle_uid);
        // SAFETY: live provider for the test window's model.
        unsafe {
            assert_eq!(
                expand.ExpandCollapseState().unwrap(),
                ExpandCollapseState_Expanded
            );
            panel_toggle.Toggle().unwrap();
        }
        drain_act(&mut s);
        assert!(s.markup.doc.frame().is_some());
        // Toggle on the Frame toolbar button while expanded switches it back off.
        // SAFETY: live provider for the test window's model.
        unsafe {
            toggle.Toggle().unwrap();
        }
        drain_act(&mut s);
        assert!(s.markup.doc.frame().is_none());
        assert!(s.markup.flyout.is_some());
        // SAFETY: live provider for the test window's model.
        unsafe {
            expand.Collapse().unwrap();
        }
        drain_act(&mut s);
        assert!(s.markup.flyout.is_none());

        // Ordinary activation stays as before: first press adds frame, second opens options, third closes.
        s.click_toolbar(ControlId::Frame, false);
        assert!(s.markup.doc.frame().is_some() && s.markup.flyout.is_none());
        s.click_toolbar(ControlId::Frame, false);
        assert!(s.markup.doc.frame().is_some() && s.markup.flyout.is_some());
        s.click_toolbar(ControlId::Frame, false);
        assert!(s.markup.doc.frame().is_some() && s.markup.flyout.is_none());
    }
}
