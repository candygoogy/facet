//! Keyboard shortcuts and their text form, such as `Win+Shift+S`, `PrtScn` or `Ctrl+Alt+F10`.

use std::fmt;
use std::str::FromStr;

/// A key combination: modifiers plus one main key.
///
/// The text form lists the modifiers in the order Win, Ctrl, Alt, Shift, then the key,
/// joined by `+`. A shortcut needs at least one modifier unless its key is `PrtScn` or
/// F1 to F24.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Shortcut {
    /// Either Ctrl key is held.
    pub ctrl: bool,
    /// Either Alt key is held.
    pub alt: bool,
    /// Either Shift key is held.
    pub shift: bool,
    /// Either Windows key is held.
    pub win: bool,
    /// The main key.
    pub key: Key,
}

/// The main key of a shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// A letter, `'A'` to `'Z'` (upper case).
    Letter(char),
    /// A digit on the main keyboard row, 0 to 9.
    Digit(u8),
    /// A function key, F1 to F24.
    F(u8),
    /// The Print Screen key, written `PrtScn`.
    PrintScreen,
}

impl Key {
    /// The Windows virtual-key code of this key (`VK_*`), or `None` if the key is out of
    /// range (a letter outside A to Z, a digit above 9, a function key outside 1 to 24).
    pub fn vk(&self) -> Option<u16> {
        match *self {
            Key::Letter(c) if c.is_ascii_uppercase() => Some(c as u16),
            Key::Digit(d) if d <= 9 => Some(0x30 + u16::from(d)),
            Key::F(n) if (1..=24).contains(&n) => Some(0x70 + u16::from(n) - 1),
            Key::PrintScreen => Some(0x2C),
            _ => None,
        }
    }

    fn is_valid(&self) -> bool {
        self.vk().is_some()
    }

    /// `PrtScn` and F1 to F24 may stand alone; letters and digits need a modifier.
    fn may_stand_alone(&self) -> bool {
        matches!(self, Key::PrintScreen | Key::F(_))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Letter(c) => write!(f, "{c}"),
            Key::Digit(d) => write!(f, "{d}"),
            Key::F(n) => write!(f, "F{n}"),
            Key::PrintScreen => f.write_str("PrtScn"),
        }
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (held, name) in [
            (self.win, "Win"),
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
        ] {
            if held {
                write!(f, "{name}+")?;
            }
        }
        write!(f, "{}", self.key)
    }
}

/// Why a shortcut's text could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid shortcut {text:?}: {reason}")]
pub struct ShortcutError {
    /// The text that was read.
    pub text: String,
    /// What is wrong with it.
    pub reason: String,
}

impl FromStr for Shortcut {
    type Err = ShortcutError;

    /// Reads the text form. Names are matched without regard to case and spaces around
    /// `+` are allowed, so `ctrl + alt + f10` reads as `Ctrl+Alt+F10`.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let fail = |reason: &str| ShortcutError {
            text: text.to_owned(),
            reason: reason.to_owned(),
        };
        let mut parts = text.split('+').map(str::trim);
        let key_text = parts.next_back().unwrap_or_default();
        let mut shortcut = Shortcut {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: parse_key(key_text).ok_or_else(|| fail("unknown key"))?,
        };
        for part in parts {
            let slot = if part.eq_ignore_ascii_case("ctrl") {
                &mut shortcut.ctrl
            } else if part.eq_ignore_ascii_case("alt") {
                &mut shortcut.alt
            } else if part.eq_ignore_ascii_case("shift") {
                &mut shortcut.shift
            } else if part.eq_ignore_ascii_case("win") {
                &mut shortcut.win
            } else {
                return Err(fail("unknown modifier"));
            };
            if *slot {
                return Err(fail("modifier given twice"));
            }
            *slot = true;
        }
        let any_modifier = shortcut.ctrl || shortcut.alt || shortcut.shift || shortcut.win;
        if !any_modifier && !shortcut.key.may_stand_alone() {
            return Err(fail(
                "needs Ctrl, Alt, Shift or Win unless the key is PrtScn or F1 to F24",
            ));
        }
        Ok(shortcut)
    }
}

fn parse_key(text: &str) -> Option<Key> {
    if text.eq_ignore_ascii_case("prtscn") {
        return Some(Key::PrintScreen);
    }
    let mut chars = text.chars();
    if let (Some(c), None) = (chars.next(), chars.clone().next()) {
        if c.is_ascii_alphabetic() {
            return Some(Key::Letter(c.to_ascii_uppercase()));
        }
        if let Some(d) = c.to_digit(10) {
            return u8::try_from(d).ok().map(Key::Digit);
        }
        return None;
    }
    let number = text.strip_prefix(['F', 'f'])?;
    if number.starts_with('0') || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let key = Key::F(number.parse().ok()?);
    key.is_valid().then_some(key)
}

impl TryFrom<String> for Shortcut {
    type Error = ShortcutError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Shortcut> for String {
    fn from(shortcut: Shortcut) -> Self {
        shortcut.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_text_round_trips() {
        for t in ["Win+Shift+S", "PrtScn", "Ctrl+Alt+F10", "Ctrl+Shift+4"] {
            assert_eq!(t.parse::<Shortcut>().unwrap().to_string(), t);
        }
    }

    #[test]
    fn bare_letter_is_rejected() {
        assert!("S".parse::<Shortcut>().is_err());
    }
}
