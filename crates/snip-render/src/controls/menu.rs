//! The mode menu, the bar's input handling and text context menus.

use std::sync::Arc;

use snip_draw::default_style;
use snip_geometry::{Mode, Point, Rect};

use super::flyout::{Flyout, FlyoutKind, flyout};
use super::{Bar, Control, ControlId, ControlState, ToolKeys};

/// Commands for editable captions, distinct from recognised text actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptionCommand {
    /// Undo the last caption change.
    Undo,
    /// Reapply an undone caption change.
    Redo,
    /// Copy the selected characters and remove them on success.
    Cut,
    /// Copy the selected characters.
    Copy,
    /// Insert clipboard text at the caret or replace the selection.
    Paste,
    /// Select all characters in this caption.
    SelectAll,
    /// Restore the default formatting for the selection or the full caption.
    ClearFormatting,
    /// Return to editing the caption.
    Edit,
    /// Make a second copy of this caption.
    Duplicate,
    /// Bring the caption forward one layer.
    Forward,
    /// Send the caption backward one layer.
    Backward,
    /// Restore the caption's original orientation.
    ResetRotation,
    /// Remove the caption.
    Delete,
}

/// An item of the text menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextMenuItem {
    /// "Copy text": copies the selected words.
    CopyText,
    /// "Select all": selects every word.
    SelectAll,
    /// "Redact text": covers the selected words.
    RedactText,
    /// "Remove redaction": takes away the redaction under the pointer.
    RemoveRedaction,
}

/// What the text menu was opened over, which decides its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextMenuKind {
    /// A word in Scan text mode: Copy text, Select all and Redact text.
    Word,
    /// A word of the Text extractor, whose picture is never copied: Copy text and Select
    /// all.
    CopyOnly,
    /// A redaction: Remove redaction.
    Redaction,
}

impl TextMenuKind {
    /// The menu's items, from the top.
    pub(super) fn items(self) -> &'static [TextMenuItem] {
        use TextMenuItem::{CopyText, RedactText, RemoveRedaction, SelectAll};
        match self {
            TextMenuKind::Word => &[CopyText, SelectAll, RedactText],
            TextMenuKind::CopyOnly => &[CopyText, SelectAll],
            TextMenuKind::Redaction => &[RemoveRedaction],
        }
    }
}

/// The text menu for a right-click at `at` on recognised text, opening there as the
/// editor's right-click menu does and kept inside `bounds`, with the items of `kind`. They
/// are [`ControlId::TextMenu`]; it is a [`Flyout`] of kind [`FlyoutKind::TextMenu`],
/// painted and hit-tested as every flyout is.
pub fn text_menu(kind: TextMenuKind, at: Point, bounds: Rect, scale_percent: u32) -> Flyout {
    let anchor = Rect {
        left: at.x,
        top: at.y,
        right: at.x + 1,
        bottom: at.y + 1,
    };
    flyout(
        FlyoutKind::TextMenu(kind),
        anchor,
        bounds,
        scale_percent,
        &default_style(),
    )
}

/// A drop-down menu: a flyout of items under its button.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Menu {
    /// The flyout, in physical pixels.
    pub rect: Rect,
    /// The items, top to bottom. `tooltip` holds each item's label.
    pub items: Vec<Control>,
    /// Whether the flyout is shown.
    pub open: bool,
    /// The item under the pointer or chosen with the arrow keys; never a disabled one.
    pub highlight: Option<ControlId>,
    /// The drop-down button that opens it.
    pub button: ControlId,
    /// The keys its tools' rows show. Its bar's, kept here too: a menu fades out over the
    /// bar that takes its place.
    pub tool_keys: Option<Arc<ToolKeys>>,
}

impl Clone for Menu {
    fn clone(&self) -> Self {
        Self {
            items: self.items.clone(),
            tool_keys: self.tool_keys.clone(),
            ..*self
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.rect = source.rect;
        self.items.clone_from(&source.items);
        self.open = source.open;
        self.highlight = source.highlight;
        self.button = source.button;
        self.tool_keys.clone_from(&source.tool_keys);
    }
}

impl Menu {
    /// A menu with no items, which never opens: for bars without a drop-down.
    pub(crate) fn none() -> Menu {
        Menu {
            rect: Rect::default(),
            items: Vec::new(),
            open: false,
            highlight: None,
            button: ControlId::ModeMenu,
            tool_keys: None,
        }
    }
}

/// What the bar did with a click or a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarResponse {
    /// Not for the bar: the overlay handles it (a selection starts, Esc closes the overlay).
    Ignored,
    /// The bar used it (the menu opened or closed, or the bar's background was clicked).
    Handled,
    /// A button was clicked or a menu item picked. A picked mode is already the bar's
    /// [`Bar::mode`].
    Activated(ControlId),
}

/// The keys the bar handles. Tab is [`Bar::next_focus`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKey {
    /// Enter: opens the menu on the focused drop-down, picks the highlighted item.
    Enter,
    /// Space: as Enter.
    Space,
    /// Alt+Down: opens or closes the menu on the focused drop-down.
    AltDown,
    /// Up arrow: the item above, wrapping.
    Up,
    /// Down arrow: the item below, wrapping.
    Down,
    /// Esc: closes the menu (only the menu while it is open).
    Escape,
}

impl Bar {
    /// Whether the mode menu is open.
    pub fn menu_open(&self) -> bool {
        self.menu.open
    }

    /// A click at `p`. While the menu is open: an item is picked, the drop-down button
    /// closes the menu, a click elsewhere closes it too. While closed: the drop-down
    /// button opens the menu, another button is activated.
    pub fn click(&mut self, p: Point) -> BarResponse {
        if self.menu.open {
            if let Some(id) = self.hit(p) {
                return self.pick(id);
            }
            if !self.menu.rect.contains(p) {
                self.close_menu();
            }
            return BarResponse::Handled;
        }
        match self.hit(p) {
            Some(id) if self.is_dropdown(id) => {
                self.open_menu(id);
                BarResponse::Handled
            }
            Some(id) => BarResponse::Activated(id),
            None if self.rect.contains(p) => BarResponse::Handled,
            None => BarResponse::Ignored,
        }
    }

    /// A key, with keyboard focus on `focus`.
    pub fn key(&mut self, focus: Option<ControlId>, key: MenuKey) -> BarResponse {
        if !self.menu.open {
            let opens = matches!(key, MenuKey::Enter | MenuKey::Space | MenuKey::AltDown);
            if opens && let Some(id) = focus.filter(|id| self.is_dropdown(*id)) {
                self.open_menu(id);
                return BarResponse::Handled;
            }
            return BarResponse::Ignored;
        }
        match key {
            MenuKey::Up => self.move_highlight(true),
            MenuKey::Down => self.move_highlight(false),
            MenuKey::Enter | MenuKey::Space => {
                if let Some(id) = self.menu.highlight {
                    return self.pick(id);
                }
            }
            MenuKey::AltDown | MenuKey::Escape => self.close_menu(),
        }
        BarResponse::Handled
    }

    /// The pointer moved to `p` (`None`: it left the window). Highlights the menu item
    /// under it while the menu is open, otherwise marks the button under it `Hovered`.
    /// Returns whether anything changed.
    pub fn hover(&mut self, p: Option<Point>) -> bool {
        let hit = p.and_then(|p| self.hit(p));
        let mut changed = false;
        if self.menu.open && self.menu.highlight != hit {
            self.menu.highlight = hit;
            changed = true;
        }
        let on_button = if self.menu.open { None } else { hit };
        for c in &mut self.controls {
            let to = match c.state {
                ControlState::Normal if on_button == Some(c.id) => ControlState::Hovered,
                ControlState::Hovered if on_button != Some(c.id) => ControlState::Normal,
                _ => continue,
            };
            c.state = to;
            changed = true;
        }
        changed
    }

    /// Makes `mode` current: checked in the menu, its icon on the drop-down button.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        let current = ControlId::of_mode(mode);
        let Some(menu) = std::iter::once(&mut self.menu)
            .chain(self.menu_aside.as_mut())
            .find(|m| m.button == ControlId::ModeMenu)
        else {
            return;
        };
        for item in &mut menu.items {
            if item.state != ControlState::Disabled {
                item.state = if item.id == current {
                    ControlState::Checked
                } else {
                    ControlState::Normal
                };
            }
        }
        let icon = menu.items.iter().find(|i| i.id == current).map(|i| i.icon);
        if let (Some(icon), Some(button)) = (
            icon,
            self.controls
                .iter_mut()
                .find(|c| c.id == ControlId::ModeMenu),
        ) {
            button.icon = icon;
        }
    }

    #[cfg(feature = "scrolling")]
    /// Makes Scrolling current. A part is picked as in Rectangle mode, so [`Bar::mode`] is
    /// Rectangle; Scrolling is the item checked, and its icon is on the drop-down button.
    /// Any mode set afterwards ([`Bar::set_mode`]) ends it.
    pub fn set_scrolling(&mut self) {
        let Some(menu) = std::iter::once(&mut self.menu)
            .chain(self.menu_aside.as_mut())
            .find(|m| m.button == ControlId::ModeMenu)
        else {
            return;
        };
        let Some(icon) = menu
            .items
            .iter()
            .find(|item| {
                item.id == ControlId::ModeScrolling && item.state != ControlState::Disabled
            })
            .map(|item| item.icon)
        else {
            return;
        };
        self.mode = Mode::Rectangle;
        for item in &mut menu.items {
            if item.state != ControlState::Disabled {
                item.state = if item.id == ControlId::ModeScrolling {
                    ControlState::Checked
                } else {
                    ControlState::Normal
                };
            }
        }
        if let Some(button) = self
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::ModeMenu)
        {
            button.icon = icon;
        }
    }

    #[cfg(feature = "scrolling")]
    /// Scrolling is the current mode ([`Bar::set_scrolling`]).
    pub fn scrolling(&self) -> bool {
        std::iter::once(&self.menu)
            .chain(self.menu_aside.as_ref())
            .filter(|m| m.button == ControlId::ModeMenu)
            .flat_map(|m| &m.items)
            .any(|i| i.id == ControlId::ModeScrolling && i.state == ControlState::Checked)
    }

    fn enabled_items(&self) -> Vec<ControlId> {
        self.menu
            .items
            .iter()
            .filter(|i| i.state != ControlState::Disabled)
            .map(|i| i.id)
            .collect()
    }

    /// Opens the menu of drop-down `button`, which changes places with the menu kept in
    /// [`Bar::menu`] when it is the other one ([`Bar::menu_aside`]). The current item (the
    /// checked one) is highlighted, else the first enabled one.
    fn open_menu(&mut self, button: ControlId) {
        if self.menu.button != button
            && let Some(aside) = self.menu_aside.as_mut()
            && aside.button == button
        {
            std::mem::swap(&mut self.menu, aside);
        }
        let enabled = self.enabled_items();
        let current = self
            .menu
            .items
            .iter()
            .find(|i| i.state == ControlState::Checked)
            .map(|i| i.id);
        self.menu.open = true;
        self.menu.highlight = current
            .filter(|c| enabled.contains(c))
            .or_else(|| enabled.first().copied());
        for c in &mut self.controls {
            if c.state == ControlState::Hovered {
                c.state = ControlState::Normal;
            }
        }
    }

    /// Closes the open menu; the first drop-down's menu goes back into [`Bar::menu`].
    pub fn close_menu(&mut self) {
        self.menu.open = false;
        self.menu.highlight = None;
        let first = self
            .controls
            .iter()
            .map(|c| c.id)
            .find(|id| self.is_dropdown(*id));
        if let Some(aside) = self.menu_aside.as_mut()
            && first == Some(aside.button)
        {
            std::mem::swap(&mut self.menu, aside);
        }
    }

    fn move_highlight(&mut self, up: bool) {
        let enabled = self.enabled_items();
        let n = enabled.len();
        if n == 0 {
            return;
        }
        let next = match self
            .menu
            .highlight
            .and_then(|h| enabled.iter().position(|&i| i == h))
        {
            None if up => n - 1,
            None => 0,
            Some(i) if up => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
        };
        self.menu.highlight = enabled.get(next).copied();
    }

    fn pick(&mut self, id: ControlId) -> BarResponse {
        if let Some(mode) = id.mode() {
            self.set_mode(mode);
        }
        #[cfg(feature = "scrolling")]
        if id == ControlId::ModeScrolling {
            self.set_scrolling();
        }
        self.close_menu();
        BarResponse::Activated(id)
    }
}

#[cfg(test)]
mod tests {
    use super::CaptionCommand::*;
    use super::*;

    #[cfg(feature = "scrolling")]
    /// Scrolling is its own row: checked while on, with Rectangle as the bar's mode (the
    /// part is picked as a rectangle), its icon on the drop-down button; any mode set
    /// afterwards ends it, and on the Record side the row cannot be made current.
    #[test]
    fn scrolling_is_checked_alone_until_another_mode_is_set() {
        let monitor = snip_geometry::Monitor {
            id: snip_geometry::MonitorId(1),
            bounds: Rect {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            scale_percent: 100,
            hdr: false,
        };
        let mut bar = crate::capture_bar(&monitor, Mode::Window, false, true, false, true);
        assert_eq!(
            bar.menu.items.get(3).map(|i| (i.id, i.tooltip)),
            Some((ControlId::ModeScrolling, "Scrolling"))
        );
        assert_eq!(bar.menu.items[2].id, ControlId::ModeFullScreen);
        assert_eq!(bar.menu.items[4].id, ControlId::ModeFreeform);
        assert!(!bar.scrolling());
        bar.set_scrolling();
        assert!(bar.scrolling());
        assert_eq!(bar.mode, Mode::Rectangle);
        let checked: Vec<ControlId> = bar
            .menu
            .items
            .iter()
            .filter(|i| i.state == ControlState::Checked)
            .map(|i| i.id)
            .collect();
        assert_eq!(checked, [ControlId::ModeScrolling]);
        let icon = |bar: &Bar| {
            bar.controls
                .iter()
                .find(|c| c.id == ControlId::ModeMenu)
                .map(|c| c.icon)
        };
        assert_eq!(icon(&bar), Some('\u{EC8F}'));
        bar.set_mode(Mode::Rectangle);
        assert!(!bar.scrolling());
        assert_eq!(icon(&bar), Some('\u{F407}'));

        let mut video = crate::capture_bar(&monitor, Mode::Window, false, true, true, true);
        assert_eq!(video.menu.items[3].state, ControlState::Disabled);
        video.set_scrolling();
        assert!(!video.scrolling());
        assert_eq!(video.mode, Mode::Window);
    }

    #[test]
    fn annotation_context_menus_keep_disabled_commands_out_of_hit_testing() {
        let bounds = Rect {
            left: -480,
            top: -600,
            right: 0,
            bottom: 0,
        };
        let anchor = Rect {
            left: -24,
            top: -24,
            right: -23,
            bottom: -23,
        };
        for frame in [false, true] {
            for active in [false, true] {
                let kind = FlyoutKind::CaptionMenu {
                    frame,
                    selection: active,
                    undo: active,
                    redo: !active,
                    rotated: active,
                    forward: active,
                    backward: !active,
                };
                let f = flyout(kind, anchor, bounds, 200, &default_style());
                assert_eq!(f.rect.intersect(&bounds), Some(f.rect));
                assert_eq!((f.rect.right, f.rect.bottom), (anchor.left, anchor.top));
                let commands: &[_] = if frame {
                    &[Edit, Duplicate, Forward, Backward, ResetRotation, Delete]
                } else {
                    &[Undo, Redo, Cut, Copy, Paste, SelectAll, ClearFormatting]
                };
                assert_eq!(f.controls.len(), commands.len());
                for (row, &cmd) in f.controls.iter().zip(commands) {
                    let enabled = match cmd {
                        Undo | Cut | Copy | Forward | ResetRotation => active,
                        Redo | Backward => !active,
                        _ => true,
                    };
                    assert_eq!(row.id, ControlId::CaptionCommand(cmd));
                    let p = Point {
                        x: row.rect.left,
                        y: row.rect.top,
                    };
                    assert_eq!(f.hit(p), enabled.then_some(row.id));
                    assert_eq!(row.state == ControlState::Disabled, !enabled);
                }
            }
        }
    }
}
