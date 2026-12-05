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

/// Whether Windows has had a notification from Facet: it lists a program in its
/// notification settings (priority notifications included) only from its first
/// notification on, under a key named by the app ID. Read only: the key is Windows' own.
pub fn has_notified(store: &dyn Store) -> bool {
    store
        .subkeys(NOTIFICATION_SETTINGS)
        .iter()
        .any(|k| k.eq_ignore_ascii_case(notification::APP_ID))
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

/// Whether Task Manager's Startup apps has Facet turned off, so Windows skips its Run value
/// at sign-in whatever Facet's own setting says. The value's first byte is odd when off.
pub fn startup_off_in_windows() -> bool {
    let Some(subkey) = crate::journal::hkcu_subkey(STARTUP_APPROVED) else {
        return false;
    };
    crate::journal::reg_read(subkey, footprint::STARTUP.value)
        .is_some_and(|(_, bytes)| startup_bytes_off(&bytes))
}

/// See [`startup_off_in_windows`]: 2 or 6 is on, 3 or 7 off.
fn startup_bytes_off(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|b| b & 1 == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Holds subkey names only.
    struct Keys(Vec<(&'static str, &'static str)>);

    impl Store for Keys {
        fn read(&self, _key: &str, _value: &str) -> Option<String> {
            None
        }
        fn write(&mut self, _key: &str, _value: &str, _data: Option<&str>) {}
        fn subkeys(&self, key: &str) -> Vec<String> {
            let parent = self.0.iter().filter(|(p, _)| p.eq_ignore_ascii_case(key));
            parent.map(|(_, k)| (*k).to_owned()).collect()
        }
    }

    #[test]
    fn notified_only_once_windows_keeps_facets_own_key() {
        assert!(!has_notified(&Keys(vec![])));
        // Another app's key, and the copy named snip's, are not Facet's.
        let others = vec![
            (
                NOTIFICATION_SETTINGS,
                "Microsoft.ScreenSketch_8wekyb3d8bbwe!App",
            ),
            (NOTIFICATION_SETTINGS, notification::LEGACY_APP_ID),
        ];
        assert!(!has_notified(&Keys(others.clone())));
        let mut with_facet = others;
        with_facet.push((NOTIFICATION_SETTINGS, "facet.capture"));
        assert!(has_notified(&Keys(with_facet)));
    }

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

    #[test]
    fn task_manager_s_odd_first_byte_is_off() {
        assert!(!super::startup_bytes_off(&[2, 0, 0, 0]));
        assert!(!super::startup_bytes_off(&[6, 0]));
        assert!(super::startup_bytes_off(&[3, 0, 0, 0]));
        assert!(super::startup_bytes_off(&[7]));
        assert!(!super::startup_bytes_off(&[]));
    }
}
