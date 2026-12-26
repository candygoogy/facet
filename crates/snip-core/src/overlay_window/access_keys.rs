//! Access keys on the capture bar and the Quick markup toolbar: Alt pressed and released alone shows a key tip under
//! each of their controls that has one; its letter then acts as a click: A opens the mode
//! drop-down, S switches Photo and Video, Q turns Quick markup on or off, M opens More
//! tools, X closes; on the toolbar B, H, ER, P choose the pen, the highlighter, the eraser
//! and the shapes (a second time, their flyout), U and R undo and redo, C copies, and in
//! Scan text mode TC, TQ, TY copy all text, redact, open the redaction options. A key of
//! two letters takes them one after the other: the first leaves only the tips it starts.
//! Alt held with the letter acts too, with no tips shown (or those the first letter
//! leaves). The tips go on Esc, on a second Alt, on a click, on any other key and once a
//! key acts. The Record side has no Quick markup, no More tools and no toolbar letters.
//!
//! The letters come from [`snip_render::bar_key_tips`].

use snip_geometry::Layout;
use snip_render::{ControlId, KeyMatch, KeyTips, MenuKey, bar_key_tips};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_LMENU, VK_MENU, VK_RMENU};

use super::misclick::bar_away;
use super::scan::centre_of_rect;
use super::toolbar_keys::on_toolbar;
use super::{Mods, Session, State};

/// The access keys' state of an open overlay.
#[derive(Debug, Clone, Default)]
pub(super) struct AccessKeys {
    /// The key tips shown, while Alt shows them.
    pub(super) shown: Option<KeyTips>,
    /// Alt went down and nothing else was pressed or clicked since: its release shows the
    /// tips, or hides them.
    alt_alone: bool,
    /// The letters typed of a key of two (Eraser's E of ER), while the tips it starts show.
    typed: String,
}

impl State {
    /// Alt went down; `repeat` for an auto-repeat, which changes nothing.
    pub(super) fn on_alt_down(&mut self, repeat: bool) {
        if let Some(s) = &mut self.session
            && !repeat
        {
            s.access.alt_alone = true;
        }
    }

    /// Alt went up: alone (nothing pressed or clicked since it went down) it shows the key
    /// tips, or hides them when shown. True when it was alone: the overlay has no menu bar
    /// for Windows to enter.
    pub(super) fn on_alt_up(&mut self) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if !std::mem::take(&mut s.access.alt_alone) {
            return false;
        }
        s.access.typed.clear();
        s.access.shown = match s.access.shown.take() {
            Some(_) => None,
            None => key_tips_now(s, &self.layout),
        };
        self.redraw();
        true
    }

    /// The key tips go, if shown (a click, or the overlay acts on something else).
    pub(super) fn hide_key_tips(&mut self) {
        let Some(s) = &mut self.session else { return };
        s.access.alt_alone = false;
        s.access.typed.clear();
        if s.access.shown.take().is_some() {
            self.redraw();
        }
    }

    /// A key other than Alt, before anything else sees it: Alt is no longer alone. While
    /// the tips show, Esc hides them, a tip's letter acts and any other letter does
    /// nothing; with Alt held a tip's letter acts too. True when the key was used; any
    /// other key hides the tips and goes on to its own meaning (Alt+arrows turn a shape,
    /// Alt+Down opens the drop-down).
    pub(super) fn access_key(&mut self, vk: u16, mods: Mods) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        if is_alt(vk) {
            return false;
        }
        s.access.alt_alone = false;
        if super::is_modifier(vk) {
            return false;
        }
        let shown = s.access.shown.is_some();
        let letter = u8::try_from(vk)
            .ok()
            .filter(u8::is_ascii_uppercase)
            .map(char::from);
        if !shown && !mods.alt {
            return false;
        }
        if shown && vk == VK_ESCAPE.0 {
            self.hide_key_tips();
            return true;
        }
        let Some(letter) = letter.filter(|_| !mods.ctrl) else {
            self.hide_key_tips();
            return false;
        };
        let tips = match s.access.shown.take() {
            Some(t) => Some(t),
            None => key_tips_now(s, &self.layout),
        };
        let typed = format!("{}{letter}", s.access.typed);
        match tips.as_ref().map_or(KeyMatch::None, |t| t.find(&typed)) {
            KeyMatch::Acts(id) => {
                s.access.typed.clear();
                // The bars may have changed under the tips (a hotkey, a screen reader).
                let there = key_tips_now(s, &self.layout)
                    .is_some_and(|t| t.tips.iter().any(|t| t.id == id));
                self.redraw();
                if there {
                    self.act_on_key(id);
                }
            }
            // The first letter of a key of two: only the tips it starts stay, shown.
            KeyMatch::Starts => {
                s.access.shown = tips.map(|t| t.narrowed(&typed));
                s.access.typed = typed;
                self.redraw();
            }
            KeyMatch::None => {
                // A letter no tip has: the tips stay, and Alt+letter goes on as before.
                s.access.shown = tips.filter(|_| shown);
                return shown;
            }
        }
        true
    }

    /// The access key of `id` acts: a drop-down opens its menu, anything else is clicked.
    fn act_on_key(&mut self, id: ControlId) {
        let Some(s) = &mut self.session else { return };
        if on_toolbar(s, id) {
            self.press_toolbar(id);
        } else if s.bar.is_dropdown(id) {
            let response = s.bar.key(Some(id), MenuKey::AltDown);
            self.respond(response);
        } else {
            self.activate(id);
        }
    }
}

/// Alt, either one or neither said.
pub(super) fn is_alt(vk: u16) -> bool {
    [VK_MENU, VK_LMENU, VK_RMENU].iter().any(|k| k.0 == vk)
}

/// The key tips of the capture bar as it stands, then the Quick markup toolbar's (not the
/// Record side's Start bar), each kept inside its monitor; `None` while the bar is away, a
/// button is held, a menu is open or the colour picker replaces the bar.
fn key_tips_now(s: &Session, layout: &Layout) -> Option<KeyTips> {
    if bar_away(s) || s.press.is_some() || s.is_picker() || s.bar.menu_open() {
        return None;
    }
    let within = |r| layout.nearest(centre_of_rect(r)).bounds;
    let mut tips = bar_key_tips(&s.bar, within(s.bar.rect));
    if let Some(toolbar) = s.markup.shown_toolbar().filter(|_| !s.is_recording()) {
        tips = tips.join(bar_key_tips(toolbar, within(toolbar.rect)));
    }
    Some(tips).filter(|t| !t.tips.is_empty())
}
