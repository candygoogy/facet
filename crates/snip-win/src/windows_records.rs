//! The records Windows keeps about Facet by itself, which no journal knows: the per-app
//! notification settings (keyed by the app ID), Task Manager's startup on/off (keyed by the
//! Run value's name) and the tray icon's settings (keyed by the program's path). Facet never
//! writes them; uninstalling removes them,
//! the ones under the names of the copy named snip included.

use std::path::Path;

use crate::footprint::{self, Footprint};
use crate::journal::RegistryStore;
use crate::{Store, notification};

/// Windows' per-app notification settings: one key per app ID.
const NOTIFICATION_SETTINGS: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Notifications\Settings";
/// Task Manager's startup on/off: one value per Run value name.
const STARTUP_APPROVED: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
/// The tray icons' settings: one subkey per icon, named by a number, with the program's
/// path in `ExecutablePath`.
const NOTIFY_ICON_SETTINGS: &str = r"HKCU\Control Panel\NotifyIconSettings";
const EXECUTABLE_PATH: &str = "ExecutablePath";
/// The Run value name of the copy named snip.
const LEGACY_RUN_NAME: &str = "snip";

/// The notification settings keys of Facet and of the copy named snip.
fn notification_keys() -> [String; 2] {
    [notification::APP_ID, notification::LEGACY_APP_ID]
        .map(|id| format!(r"{NOTIFICATION_SETTINGS}\{id}"))
}

/// The Run value names of Facet and of the copy named snip.
fn startup_names() -> [&'static str; 2] {
    [footprint::STARTUP.value, LEGACY_RUN_NAME]
}

/// The tray icon subkeys (full keys) whose program path satisfies `matches`.
fn tray_keys(store: &dyn Store, matches: impl Fn(&str) -> bool) -> Vec<String> {
    store
        .subkeys(NOTIFY_ICON_SETTINGS)
        .into_iter()
        .map(|id| format!(r"{NOTIFY_ICON_SETTINGS}\{id}"))
        .filter(|key| {
            store
                .read(key, EXECUTABLE_PATH)
                .is_some_and(|p| matches(&p))
        })
        .collect()
}

/// `a` and `b` name the same file: equal but for case and the kind of slash.
fn same_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.replace('/', "\\");
    norm(a).eq_ignore_ascii_case(&norm(b))
}

/// Removes Windows' own records about Facet and the copy named snip from `store`: the
/// notification settings keys, the startup on/off values, and every tray icon subkey whose
/// program path is one of `programs` exactly (but for case). Other programs' records stay.
pub fn remove(store: &mut dyn Store, programs: &[&Path]) {
    for key in notification_keys() {
        store.remove_key_tree(&key);
    }
    for name in startup_names() {
        store.write(STARTUP_APPROVED, name, None);
    }
    let programs: Vec<String> = programs
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let ours = tray_keys(store, |path| programs.iter().any(|p| same_path(p, path)));
    for key in ours {
        store.remove_key_tree(&key);
    }
}

/// The records for the registry snapshot. The tray icon subkeys are found by looking (read
/// only) for a program named `facet.exe` or `snip.exe`, wherever it ran from.
pub(crate) fn footprint(fp: &mut Footprint) {
    for key in notification_keys() {
        fp.key(&key);
    }
    for name in startup_names() {
        fp.value(STARTUP_APPROVED, name);
    }
    let ours = tray_keys(&RegistryStore, |path| {
        let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
        file.eq_ignore_ascii_case("facet.exe") || file.eq_ignore_ascii_case("snip.exe")
    });
    for key in ours {
        fp.key(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_match_but_for_case_and_slashes_only() {
        let exe = r"C:\Users\u\AppData\Local\Programs\Facet\facet.exe";
        assert!(same_path(exe, &exe.to_uppercase()));
        assert!(same_path(exe, &exe.replace('\\', "/")));
        assert!(!same_path(
            exe,
            r"C:\Users\u\AppData\Local\Programs\Facet\facet.exe.old"
        ));
        assert!(!same_path(exe, r"D:\Facet\facet.exe"));
    }
}
