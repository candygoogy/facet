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
        if let ControlId::FrameItem(item) = id {
            let Some(f) = &self.markup.flyout else { return };
            let Some(c) = f
                .controls
                .iter()
                .find(|c| c.id == id && c.state != ControlState::Disabled)
            else {
                return;
            };
            self.row_focus = Some(ControlId::FrameOptions);
            self.flyout_focus = Some(id);
            if let snip_render::FrameItem::Slider(key) = item {
                if let Some(s) = f.slider_for(id)
                    && let Some(n) = action.checked_sub(uia::SET_RANGE)
                    && n <= s.max as usize
                {
                    self.frame_value(key, n as u8);
                }
            } else if act == Some(Act::Press) {
                let r = c.rect;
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
        if !open || act == Act::Collapse {
            self.markup.close_flyout();
            self.flyout_focus = None;
        }
        if act == Act::Press || (act == Act::Expand && !open) {
            self.click_toolbar(id, false);
            self.markup.refresh_toolbar();
            self.focus_flyout(None);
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
        let owner = ControlId::FrameOptions;
        let anchor = bar.controls.iter().find(|c| c.id == owner).unwrap().rect;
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
        tree.editor(&bar, Some(&fly), Some(id), Point { x: -1680, y: 24 });
        let find = |id| tree.find(Key::Control(Group::Toolbar, id)).unwrap();
        let slider = &tree.elements[find(id)];
        assert_eq!(slider.role, Role::Slider(17, 100));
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
}
