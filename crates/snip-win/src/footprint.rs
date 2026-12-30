//! Every registry value and key snip can touch, and a read-only text snapshot of them, for
//! `cargo xtask regsnap` / `regdiff` a snapshot before install and one
//! after uninstall must match.
//!
//! The list is built from the modules' own lists (the journal ids and keys of
//! [`crate::screenclip`] and [`crate::notification`], the settings below), so a value added to a module is not missed.

use windows::Win32::System::Registry::{
    REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ,
};

use crate::journal::{hkcu_subkey, key_counts, reg_read};
use crate::{legacy, notification, screenclip, windows_records};

/// A Windows setting Core changes through the journal.
#[derive(Debug, Clone, Copy)]
pub struct SystemSetting {
    /// The journal id.
    pub id: &'static str,
    /// The key, `HKCU\...`.
    pub key: &'static str,
    /// The value name.
    pub value: &'static str,
}

/// Windows' "Use the Print screen key to open Snipping Tool"; Core sets it to 0 so PrtScn
/// reaches its hotkey.
pub const PRINT_SCREEN: SystemSetting = SystemSetting {
    id: "print-screen",
    key: r"HKCU\Control Panel\Keyboard",
    value: "PrintScreenKeyForSnippingEnabled",
};
/// The per-user startup entry.
pub const STARTUP: SystemSetting = SystemSetting {
    id: "startup",
    key: r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
    value: "Facet",
};

/// The keys and values snip can touch; modules add theirs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Footprint {
    keys: Vec<String>,
    values: Vec<(String, String)>,
}

impl Footprint {
    /// Adds a key whose existence matters.
    pub fn key(&mut self, key: &str) {
        self.keys.push(key.to_owned());
    }

    /// Adds a value (`""` is the key's default value).
    pub fn value(&mut self, key: &str, value: &str) {
        self.values.push((key.to_owned(), value.to_owned()));
    }

    /// The keys, sorted and without repeats.
    pub fn keys(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.keys.iter().map(String::as_str).collect();
        v.sort_unstable_by_key(|k| k.to_ascii_lowercase());
        v.dedup_by_key(|k| k.to_ascii_lowercase());
        v
    }

    /// The values as (key, name), sorted and without repeats.
    pub fn values(&self) -> Vec<(&str, &str)> {
        let mut v: Vec<(&str, &str)> = self
            .values
            .iter()
            .map(|(k, n)| (k.as_str(), n.as_str()))
            .collect();
        v.sort_unstable_by_key(|(k, n)| (k.to_ascii_lowercase(), n.to_ascii_lowercase()));
        v.dedup_by_key(|(k, n)| (k.to_ascii_lowercase(), n.to_ascii_lowercase()));
        v
    }
}

/// Everything snip can touch in the registry. Each module that writes or reads registry
/// values contributes here.
pub fn registry_footprint() -> Footprint {
    let mut fp = Footprint::default();
    for s in [PRINT_SCREEN, STARTUP] {
        fp.key(s.key);
        fp.value(s.key, s.value);
    }
    screenclip::footprint(&mut fp);
    crate::open_with::footprint(&mut fp);
    // The Windows notification's click handler. Its app ID lives on the Start
    // menu shortcut, which the installer owns, not in the registry.
    notification::footprint(&mut fp);
    // What the copy named snip wrote under names Facet no longer uses: a snapshot shows it
    // going after the first start.
    legacy::footprint(&mut fp);
    // What Windows itself keeps about Facet (notification settings, startup on/off, tray
    // icon settings), which uninstalling removes too.
    windows_records::footprint(&mut fp);
    fp
}

/// Text of a value for the snapshot: `type:data`, on one line.
fn describe(key: &str, value: &str) -> Option<String> {
    let (ty, bytes) = reg_read(hkcu_subkey(key)?, value)?;
    let text = match ty {
        REG_DWORD => format!(
            "dword:{}",
            u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?)
        ),
        REG_QWORD => format!(
            "qword:{}",
            u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?)
        ),
        REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ => {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            let name = match ty {
                REG_SZ => "sz",
                REG_EXPAND_SZ => "expand_sz",
                _ => "multi_sz",
            };
            format!("{name}:{}", String::from_utf16_lossy(&units).escape_debug())
        }
        REG_BINARY => format!("binary:{}", hex(&bytes)),
        other => format!("type{}:{}", other.0, hex(&bytes)),
    };
    Some(text)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Reads [`registry_footprint`] and returns the snapshot text: a `key = <exists>` or
/// `key = <absent>` line per key, and a `key\value = type:data` or `key\value = <absent>`
/// line per value, sorted. Read only: nothing is written, created or deleted.
pub fn snapshot() -> String {
    let fp = registry_footprint();
    let mut lines: Vec<String> = Vec::new();
    for key in fp.keys() {
        let counts = hkcu_subkey(key).and_then(key_counts);
        let state = match counts {
            None => "<absent>",
            Some((0, 0)) if crate::open_with::shared_key(key) => "<empty>",
            // A new extension can contain just the empty shared child.
            Some((1, 0))
                if crate::open_with::shared_key(key)
                    && key
                        .rsplit_once('\\')
                        .is_some_and(|(_, leaf)| leaf.starts_with('.'))
                    && hkcu_subkey(key)
                        .and_then(|s| key_counts(&format!(r"{s}\OpenWithProgids")))
                        == Some((0, 0)) =>
            {
                "<empty>"
            }
            _ => "<exists>",
        };
        lines.push(format!("{key} = {state}"));
    }
    for (key, value) in fp.values() {
        let shown = if value.is_empty() { "(default)" } else { value };
        let data = describe(key, value).unwrap_or_else(|| "<absent>".to_owned());
        lines.push(format!("{key}\\{shown} = {data}"));
    }
    lines.sort_by_key(|l| l.to_ascii_lowercase());
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_footprint_holds_every_journal_value_and_the_settings() {
        let fp = registry_footprint();
        let values = fp.values();
        assert!(values.contains(&(PRINT_SCREEN.key, PRINT_SCREEN.value)));
        assert!(values.contains(&(STARTUP.key, STARTUP.value)));
        // The "always" switch's journal values (the class's default and the command's
        // default are distinct values), the notification's, the two settings, and ProgId
        // and Hash of each of the two user-choice keys; then the 8 values snip wrote under
        // names Facet no longer uses; last Task Manager's startup on/off under both names.
        assert_eq!(
            values.len(),
            screenclip::journal_ids().count()
                + notification::journal_ids().count()
                + 2
                + 4
                + 8
                + 2
                + 8
                + 2 * crate::open_with::TYPES.len(),
            "{values:?}"
        );
        assert!(
            fp.keys()
                .iter()
                .any(|k| k.ends_with(r"\Notifications\Settings\Facet.Capture"))
        );
        assert!(fp.keys().contains(&r"HKCU\Software\Facet"));
        assert!(fp.keys().contains(&r"HKCU\Software\snip"));
        assert!(fp.keys().iter().any(|k| k.ends_with(r"\LocalServer32")));
    }

    #[test]
    fn the_snapshot_is_sorted_and_one_line_per_entry() {
        let text = snapshot();
        let lines: Vec<&str> = text.lines().collect();
        let fp = registry_footprint();
        assert_eq!(lines.len(), fp.keys().len() + fp.values().len());
        assert!(lines.iter().all(|l| l.contains(" = ")));
        let mut sorted = lines.clone();
        sorted.sort_by_key(|l| l.to_ascii_lowercase());
        assert_eq!(lines, sorted);
    }
}
