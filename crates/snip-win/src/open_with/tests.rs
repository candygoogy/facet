#![allow(clippy::unwrap_used)]

use super::*;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Debug, Eq, PartialEq, Clone)]
struct Memory {
    keys: BTreeSet<String>,
    values: BTreeMap<(String, String), String>,
    fail: Option<String>,
    binary: Option<String>,
    denied: Option<String>,
    arriving: Option<String>,
}

impl Store for Memory {
    fn has_key(&self, key: &str) -> bool {
        self.keys.contains(key)
    }

    fn remove_empty_key(&mut self, key: &str) {
        if self.arriving.as_deref() == Some(key) {
            self.write(key, "Arrived", Some("new"));
        }
        assert!(
            !shared_key(key),
            "shared keys are never deletion candidates"
        );
        if !self.values.keys().any(|(k, _)| k == key)
            && !self.keys.iter().any(|k| k.starts_with(&format!(r"{key}\")))
        {
            self.keys.remove(key);
        }
    }

    fn read_registration(&self, key: &str, name: &str) -> Result<Option<String>, WinError> {
        if self.binary.as_deref() == Some(key) && self.read(key, name).is_some() {
            Err(WinError::failed("unsupported type"))
        } else {
            Ok(self.read(key, name))
        }
    }

    fn read_checked(&self, key: &str, name: &str) -> Result<Option<String>, WinError> {
        if self.denied.as_deref() == Some(key) {
            return Err(WinError::failed("no access"));
        }
        Ok(self.read(key, name))
    }

    fn read(&self, key: &str, name: &str) -> Option<String> {
        if self.denied.as_deref() == Some(key) {
            return None;
        }
        self.values.get(&(key.into(), name.into())).cloned()
    }

    fn write(&mut self, key: &str, name: &str, data: Option<&str>) {
        if self.fail.as_deref() == Some(key) {
            return;
        }
        let index = (key.into(), name.into());
        if let Some(text) = data {
            self.values.insert(index, text.into());
            let mut k = key;
            while k != ROOT {
                self.keys.insert(k.to_owned());
                k = k.rsplit_once('\\').unwrap().0;
            }
        } else {
            self.values.remove(&index);
        }
    }
}

#[test]
fn upgrade_preserves_neighbours_and_shared_keys() {
    let mut store = Memory::default();
    let png = format!(r"{ROOT}\.png");
    let app = format!(r"{ROOT}\{APP}");
    store.write(&png, "", Some("original"));
    store.write(&app, "Other", Some("untouched"));
    store.write(&format!(r"{png}\OpenWithProgids"), "Example", Some(""));
    let before = store.values.clone();
    let cmd = format!(r"{app}\shell\open\command");
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
    let exe = base.join("two Ω").join("facet.exe");
    for path in [base.join("one").join("facet.exe"), exe.clone(), exe.clone()] {
        apply(&mut store, &path, true, || {}).unwrap();
        assert_eq!(
            store.read(&cmd, ""),
            Some(format!(r#""{}" --open-with "%1""#, path.display()))
        );
        assert_eq!(store.read(&png, "").as_deref(), Some("original"));
        let mut fp = Footprint::default();
        footprint(&mut fp);
        assert!(
            fp.keys()
                .iter()
                .all(|k| k.starts_with(ROOT) && store.has_key(k))
        );
        assert!(fp.values().iter().all(|(k, n)| store.read(k, n).is_some()));
        assert!(
            !fp.values()
                .iter()
                .any(|(key, name)| key == &png && name.is_empty())
        );
    }
    for _ in 0..2 {
        apply(&mut store, &exe, false, || {}).unwrap();
    }
    assert_eq!(store.values, before);
    assert!(store.has_key(&app));
    assert!(store.has_key(&format!(r"{ROOT}\.bmp\OpenWithProgids")));
    assert!(!store.has_key(&format!(r"{ROOT}\{CLASS}")));
    assert!(!store.has_key(&cmd));
}

#[test]
fn interrupted_writes_and_removals_recover_without_a_record() {
    let exe = Path::new(r"D:\Facet\facet.exe");
    for entry in entries("") {
        let mut store = Memory {
            fail: Some(entry.key.clone()),
            ..Memory::default()
        };
        assert!(apply(&mut store, exe, true, || {}).is_err());
        let mut interrupted = store.clone();
        interrupted.fail = None;
        apply(&mut interrupted, exe, false, || {}).unwrap();
        assert!(interrupted.values.is_empty());
        store.fail = None;
        apply(&mut store, exe, true, || {}).unwrap();
        store.fail = Some(entry.key.clone());
        assert!(apply(&mut store, exe, false, || {}).is_err());
        store.fail = None;
        store.write(&entry.key, "Added later", Some("mine"));
        apply(&mut store, exe, false, || {}).unwrap();
        assert_eq!(store.values.len(), 1);
        assert_eq!(
            store.read(&entry.key, "Added later").as_deref(),
            Some("mine")
        );
        assert!(store.has_key(&entry.key));
    }
}

#[test]
fn windows_review_do_not_remove_a_living_installation() {
    let mut store = Memory::default();
    let exe = std::env::current_exe().unwrap();
    let other = Path::new(r"D:\Facet\facet.exe");
    apply(&mut store, &exe, true, || {}).unwrap();
    let before = store.clone();
    for on in [false, true] {
        // Off has nothing of its own to remove, so it is done.
        assert_eq!(apply(&mut store, other, on, || {}).is_ok(), !on);
        assert_eq!(store, before);
    }
    // A second owner protects only its branch.
    let key = format!(r"{ROOT}\{CLASS}\shell\open\command");
    store.write(&key, "", Some(r#""D:\Facet\facet.exe" --open-with "%1""#));
    apply(&mut store, other, false, || {}).unwrap();
    let app = format!(r"{ROOT}\{APP}");
    let mut expected = before.values;
    expected.retain(|(k, _), _| k.starts_with(&app));
    assert_eq!(store.values, expected);
}

#[test]
fn another_name_arriving_during_removal_keeps_its_key() {
    let exe = Path::new(r"D:\Facet\facet.exe");
    let key = format!(r"{ROOT}\{APP}\SupportedTypes");
    let mut store = Memory::default();
    apply(&mut store, exe, true, || {}).unwrap();
    store.arriving = Some(key.clone());
    apply(&mut store, exe, false, || {}).unwrap();
    assert!(store.has_key(&key));
    assert_eq!(store.read(&key, "Arrived").as_deref(), Some("new"));
    assert_eq!(store.values.len(), 1);
}

#[test]
fn windows_review_an_unreadable_command_protects_its_branch() {
    let exe = Path::new(r"D:\Facet\facet.exe");
    let mut store = Memory::default();
    apply(&mut store, exe, true, || {}).unwrap();
    let mut kept = store.values.clone();
    kept.retain(|(k, _), _| !k.starts_with(&format!(r"{ROOT}\{APP}")));
    store.denied = Some(format!(r"{ROOT}\{CLASS}\shell\open\command"));
    let _ = apply(&mut store, exe, false, || {});
    assert_eq!(store.values, kept);
}

#[test]
fn windows_review_binary_preflight_and_unconditional_removal() {
    let exe = Path::new(r"D:\Facet\facet.exe");
    let mut store = Memory::default();
    let key = format!(r"{ROOT}\.mp4\OpenWithProgids");
    store.write(&key, CLASS, Some("raw"));
    store.binary = Some(key);
    assert!(apply(&mut store, exe, true, || {}).is_err());
    assert_eq!(store.values.len(), 1);
    store.write(&format!(r"{ROOT}\{CLASS}"), "", Some("old"));
    apply(&mut store, exe, false, || {}).unwrap();
    assert!(store.values.is_empty());
}

#[test]
fn windows_review_off_without_commands_still_clears_the_rest() {
    let exe = Path::new(r"D:\Facet\facet.exe");
    let mut store = Memory::default();
    apply(&mut store, exe, true, || {}).unwrap();
    for base in [CLASS, APP] {
        store.write(&format!(r"{ROOT}\{base}\shell\open\command"), "", None);
    }
    store.fail = Some(format!(r"{ROOT}\.mp4\OpenWithProgids"));
    assert!(apply(&mut store, exe, false, || {}).is_err());
    assert_eq!(store.values.len(), 1);
    store.fail = None;
    apply(&mut store, exe, false, || {}).unwrap();
    assert!(store.values.is_empty());
}

#[test]
fn picker_and_explorer_agree() {
    assert_eq!(picture_filter(), "*.png;*.jpg;*.jpeg;*.bmp;*.webp");
    let list = entries("facet.exe");
    for &(ext, kind) in TYPES {
        let file = format!(r"D:\{}長い 名前{}", "a\\".repeat(180), ext.to_uppercase());
        assert_eq!(media(Path::new(&file)), Some(kind));
        assert!(
            list.iter()
                .any(|e| e.name == ext && e.key.ends_with("SupportedTypes"))
        );
        assert!(
            list.iter()
                .any(|e| e.key == format!(r"{ROOT}\{ext}\OpenWithProgids") && e.name == CLASS)
        );
    }
}

proptest! {
    #[test]
    fn only_a_registered_final_extension_routes(ext in "[a-zA-Z0-9]{1,9}") {
        let name = format!(r"D:\測試.png\one two.mp4.{ext}");
        let expected = match ext.to_ascii_lowercase().as_str() {
            "mp4" => Some(Media::Clip),
            "png" | "jpg" | "jpeg" | "bmp" | "webp" => Some(Media::Picture),
            _ => None,
        };
        prop_assert_eq!(media(Path::new(&name)), expected);
    }
}
