//! PowerToys' Color Picker, which takes Win+Shift+C by default too: whether it is on, and
//! its key, read from PowerToys' own settings files (never written). Whichever keyboard hook
//! was installed last gets a key both take, so Settings says so beside the colour picker's
//! key.
//!
//! The files, as PowerToys v0.100 writes them under `%LOCALAPPDATA%\Microsoft\PowerToys`:
//! - `settings.json`: `{"enabled": {"ColorPicker": true, ...}, ...}`
//! - `ColorPicker\settings.json`: `{"properties": {"ActivationShortcut": {"win": true,
//!   "ctrl": false, "alt": false, "shift": true, "code": 67, ...}, ...}, ...}`, `code` being
//!   the virtual-key code.

use std::path::PathBuf;

use serde_json::Value;
use snip_settings::Shortcut;

/// A PowerToys activation shortcut: its modifiers and its virtual-key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerToysKey {
    /// Win is held.
    pub win: bool,
    /// Ctrl is held.
    pub ctrl: bool,
    /// Alt is held.
    pub alt: bool,
    /// Shift is held.
    pub shift: bool,
    /// The key's virtual-key code.
    pub vk: u16,
}

impl PowerToysKey {
    /// Whether `shortcut` is the same key.
    pub(crate) fn is(&self, shortcut: Shortcut) -> bool {
        self.win == shortcut.win
            && self.ctrl == shortcut.ctrl
            && self.alt == shortcut.alt
            && self.shift == shortcut.shift
            && shortcut.key.vk() == Some(self.vk)
    }
}

/// The key of PowerToys' Color Picker while PowerToys has it on, read from its files; `None`
/// when it is off, PowerToys is not there, or its files cannot be read.
pub(crate) fn color_picker_key() -> Option<PowerToysKey> {
    let folder = PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join("Microsoft")
        .join("PowerToys");
    let general = std::fs::read_to_string(folder.join("settings.json")).ok()?;
    let picker = std::fs::read_to_string(folder.join("ColorPicker").join("settings.json")).ok()?;
    color_picker_key_in(&general, &picker)
}

/// [`color_picker_key`] from the two files' text: PowerToys' `settings.json` (`general`)
/// and its Color Picker's (`picker`).
pub(crate) fn color_picker_key_in(general: &str, picker: &str) -> Option<PowerToysKey> {
    let general: Value = serde_json::from_str(general).ok()?;
    if general.pointer("/enabled/ColorPicker")?.as_bool() != Some(true) {
        return None;
    }
    let picker: Value = serde_json::from_str(picker).ok()?;
    let key = picker.pointer("/properties/ActivationShortcut")?;
    let held = |name: &str| key.get(name).and_then(Value::as_bool).unwrap_or(false);
    let vk = key
        .get("code")
        .and_then(Value::as_u64)
        .and_then(|c| u16::try_from(c).ok())
        .filter(|c| *c != 0)?;
    Some(PowerToysKey {
        win: held("win"),
        ctrl: held("ctrl"),
        alt: held("alt"),
        shift: held("shift"),
        vk,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PICKER: &str = r#"{"properties":{"DefaultActivationShortcut":{"win":true,"ctrl":false,
        "alt":false,"shift":true,"code":67,"key":""},"ActivationShortcut":{"win":true,
        "ctrl":false,"alt":false,"shift":true,"code":67,"key":""},"changecursor":{"value":false},
        "copiedcolorrepresentation":"HEX"},"name":"ColorPicker","version":"2.1"}"#;

    fn general(on: bool) -> String {
        format!(r#"{{"startup":true,"enabled":{{"AdvancedPaste":false,"ColorPicker":{on}}}}}"#)
    }

    #[test]
    fn the_color_picker_s_key_counts_only_while_it_is_on() {
        let win_shift_c: Shortcut = "Win+Shift+C".parse().unwrap();
        let key = color_picker_key_in(&general(true), PICKER).expect("on, with its key");
        assert!(key.is(win_shift_c));
        assert!(!key.is("Win+Shift+T".parse().unwrap()));
        assert!(!key.is("Win+C".parse().unwrap()));
        assert_eq!(color_picker_key_in(&general(false), PICKER), None);
        // Files it cannot make sense of tell nothing.
        assert_eq!(color_picker_key_in("{}", PICKER), None);
        assert_eq!(color_picker_key_in(&general(true), "not json"), None);
    }
}
