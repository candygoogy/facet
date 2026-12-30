#![allow(clippy::unwrap_used)]

use super::*;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Debug, Eq, PartialEq, Clone)]
struct Memory {
    keys: BTreeSet<String>,
    values: BTreeMap<(String, String), String>,
    fail: Option<String>,
}

impl Store for Memory {
    fn has_key(&self, key: &str) -> bool {
        self.keys.contains(key)
    }

    fn remove_empty_key(&mut self, key: &str) {
        if !self.values.keys().any(|(k, _)| k == key)
            && !self.keys.iter().any(|k| k.starts_with(&format!(r"{key}\")))
        {
            self.keys.remove(key);
        }
    }

    fn read(&self, key: &str, name: &str) -> Option<String> {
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

fn journal(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp")
        .join(format!("open-with-{name}-{}.toml", std::process::id()))
}

#[test]
fn upgrade_preserves_first_originals_and_shared_keys() {
    let file = journal("upgrade");
    let mut store = Memory::default();
    let png = format!(r"{ROOT}\.png");
    store.write(&png, "", Some("original"));
    store.write(&format!(r"{png}\OpenWithProgids"), "Example", Some(""));
    store.keys.insert(format!(r"{ROOT}\.bmp"));
    let cmd = format!(r"{ROOT}\{APP}\shell\open\command");
    store.write(&cmd, "", Some("旧"));
    let before = store.clone();
    for dir in ["one", "two Ω", "two Ω"] {
        let exe = format!(r"D:\{dir}\Facet\facet.exe");
        install(&file, &mut store, Path::new(&exe)).unwrap();
        assert_eq!(
            store.read(&cmd, ""),
            Some(format!(r#""{exe}" --open-with "%1""#))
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
    uninstall(&file, &mut store).unwrap();
    uninstall(&file, &mut store).unwrap();
    assert_eq!(store, before);
}

#[test]
fn failed_write_rolls_back_and_a_failed_removal_survives_restart() {
    let file = journal("failure");
    let mut store = Memory::default();
    let exe = Path::new(r"D:\Facet\facet.exe");
    let key = format!(r"{ROOT}\.webp\OpenWithProgids");
    store.fail = Some(key.clone());
    assert!(install(&file, &mut store, exe).is_err());
    assert!(store.keys.is_empty());
    assert!(store.values.is_empty());
    store.fail = None;
    install(&file, &mut store, exe).unwrap();
    store.fail = Some(key.clone());
    assert!(uninstall(&file, &mut store).is_err());
    assert!(file.is_file());
    store.fail = None;
    store.write(&key, "Added later", Some(""));
    uninstall(&file, &mut store).unwrap();
    assert_eq!(store.values.len(), 1);
    assert_eq!(store.read(&key, "Added later").as_deref(), Some(""));
    assert_eq!(store.keys.len(), 2);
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
