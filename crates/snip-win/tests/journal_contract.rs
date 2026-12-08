//! Serialization and restore contract tests for the Windows-settings journal (`journal.toml`).
//!
//! Uses only an in-memory `Store` and temporary files under `CARGO_TARGET_TMPDIR` (on `D:`);
//! never reads or writes the real Windows registry.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use snip_win::{Journal, PRINT_SCREEN, STARTUP, Store, legacy, notification, screenclip};

/// In-memory `Store` recording values and emptied-key cleanup calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MemoryStore {
    values: BTreeMap<(String, String), String>,
    removed_empty_keys: Vec<String>,
}

impl Store for MemoryStore {
    fn read(&self, key: &str, value: &str) -> Option<String> {
        self.values
            .get(&(key.to_owned(), value.to_owned()))
            .cloned()
    }

    fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
        let k = (key.to_owned(), value.to_owned());
        match data {
            Some(d) => {
                self.values.insert(k, d.to_owned());
            }
            None => {
                self.values.remove(&k);
            }
        }
    }

    fn remove_empty_key(&mut self, key: &str) {
        self.removed_empty_keys.push(key.to_owned());
    }
}

/// A per-test directory under `CARGO_TARGET_TMPDIR` (inside `target/` on `D:`), removed on drop.
struct TempJournal {
    dir: PathBuf,
    file: PathBuf,
}

impl TempJournal {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "snip-win-journal-contract-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("journal.toml");
        TempJournal { dir, file }
    }

    fn write(&self, content: &str) {
        std::fs::write(&self.file, content).unwrap();
    }
}

impl Drop for TempJournal {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
const KEYBOARD_KEY: &str = r"HKCU\Control Panel\Keyboard";
const ACTIVATOR_KEY: &str =
    r"HKCU\Software\Classes\CLSID\{03240D39-C68C-440E-973A-E2E941704E6B}\LocalServer32";
const REGISTERED_APPS_KEY: &str = r"HKCU\Software\RegisteredApplications";

/// Pinned v0.1.3 `journal.toml` written by Facet with all 10 managed registry entries.
const V013_FACET_JOURNAL: &str = r#"# Windows settings Facet has changed, with their old values.
# Facet puts each back when its feature is switched off. Do not edit.

[[change]]
id = "startup"
key = 'HKCU\Software\Microsoft\Windows\CurrentVersion\Run'
value = "Facet"

[[change]]
id = "print-screen"
key = 'HKCU\Control Panel\Keyboard'
value = "PrintScreenKeyForSnippingEnabled"
old = "1"

[[change]]
id = "notification-activator"
key = 'HKCU\Software\Classes\CLSID\{03240D39-C68C-440E-973A-E2E941704E6B}\LocalServer32'
value = ""

[[change]]
id = "screenclip-class"
key = 'HKCU\Software\Classes\Facet.screenclip'
value = ""

[[change]]
id = "screenclip-url-protocol"
key = 'HKCU\Software\Classes\Facet.screenclip'
value = "URL Protocol"

[[change]]
id = "screenclip-command"
key = 'HKCU\Software\Classes\Facet.screenclip\shell\open\command'
value = ""

[[change]]
id = "screenclip-app-name"
key = 'HKCU\Software\Facet\Capabilities'
value = "ApplicationName"

[[change]]
id = "screenclip-app-description"
key = 'HKCU\Software\Facet\Capabilities'
value = "ApplicationDescription"

[[change]]
id = "screenclip-url-association"
key = 'HKCU\Software\Facet\Capabilities\URLAssociations'
value = "ms-screenclip"

[[change]]
id = "screenclip-registered-app"
key = 'HKCU\Software\RegisteredApplications'
value = "Facet"
"#;

/// Pinned legacy `snip` `journal.toml` from before the rename to Facet.
const LEGACY_SNIP_JOURNAL: &str = r#"# Windows settings snip has changed, with their old values.
# snip puts each back when its feature is switched off. Do not edit.

[[change]]
id = "startup"
key = 'HKCU\Software\Microsoft\Windows\CurrentVersion\Run'
value = "snip"

[[change]]
id = "print-screen"
key = 'HKCU\Control Panel\Keyboard'
value = "PrintScreenKeyForSnippingEnabled"
old = "1"

[[change]]
id = "notification-activator"
key = 'HKCU\Software\Classes\CLSID\{03240D39-C68C-440E-973A-E2E941704E6B}\LocalServer32'
value = ""

[[change]]
id = "screenclip-class"
key = 'HKCU\Software\Classes\snip.screenclip'
value = ""

[[change]]
id = "screenclip-url-protocol"
key = 'HKCU\Software\Classes\snip.screenclip'
value = "URL Protocol"

[[change]]
id = "screenclip-command"
key = 'HKCU\Software\Classes\snip.screenclip\shell\open\command'
value = ""

[[change]]
id = "screenclip-app-name"
key = 'HKCU\Software\snip\Capabilities'
value = "ApplicationName"

[[change]]
id = "screenclip-app-description"
key = 'HKCU\Software\snip\Capabilities'
value = "ApplicationDescription"

[[change]]
id = "screenclip-url-association"
key = 'HKCU\Software\snip\Capabilities\URLAssociations'
value = "ms-screenclip"

[[change]]
id = "screenclip-registered-app"
key = 'HKCU\Software\RegisteredApplications'
value = "snip"
"#;

#[test]
fn v013_journal_fixture_loads_looks_up_and_restores_cleanly() {
    let tmp = TempJournal::new("v013");
    tmp.write(V013_FACET_JOURNAL);

    let mut journal = Journal::open(&tmp.file).unwrap();
    assert_eq!(
        journal.pending(),
        [
            "startup",
            "print-screen",
            "notification-activator",
            "screenclip-class",
            "screenclip-url-protocol",
            "screenclip-command",
            "screenclip-app-name",
            "screenclip-app-description",
            "screenclip-url-association",
            "screenclip-registered-app",
        ]
    );

    assert_eq!(
        journal.recorded(STARTUP.id),
        Some((STARTUP.key, STARTUP.value))
    );
    assert_eq!(
        journal.recorded(PRINT_SCREEN.id),
        Some((PRINT_SCREEN.key, PRINT_SCREEN.value))
    );
    assert_eq!(
        journal.recorded("notification-activator"),
        Some((ACTIVATOR_KEY, ""))
    );
    assert_eq!(
        journal.recorded("screenclip-registered-app"),
        Some((REGISTERED_APPS_KEY, "Facet"))
    );
    assert_eq!(journal.recorded("unknown-id"), None);

    // Populate the in-memory store as v0.1.3 left it, plus an unrelated third-party entry.
    let mut store = MemoryStore::default();
    store.write(RUN_KEY, "OtherApp", Some(r#""D:\Other\app.exe""#));
    store.write(RUN_KEY, "Facet", Some(r#""D:\Apps\Facet\facet.exe""#));
    store.write(KEYBOARD_KEY, "PrintScreenKeyForSnippingEnabled", Some("0"));
    store.write(
        ACTIVATOR_KEY,
        "",
        Some(r#""D:\Apps\Facet\facet.exe" -ToastActivated"#),
    );
    store.write(
        r"HKCU\Software\Classes\Facet.screenclip",
        "",
        Some("URL:Facet screen clip"),
    );
    store.write(
        r"HKCU\Software\Classes\Facet.screenclip",
        "URL Protocol",
        Some(""),
    );
    store.write(
        r"HKCU\Software\Classes\Facet.screenclip\shell\open\command",
        "",
        Some(r#""D:\Apps\Facet\facet.exe" --uri "%1""#),
    );
    store.write(
        r"HKCU\Software\Facet\Capabilities",
        "ApplicationName",
        Some("Facet"),
    );
    store.write(
        r"HKCU\Software\Facet\Capabilities",
        "ApplicationDescription",
        Some("Screenshots and screen recordings"),
    );
    store.write(
        r"HKCU\Software\Facet\Capabilities\URLAssociations",
        "ms-screenclip",
        Some("Facet.screenclip"),
    );
    store.write(
        REGISTERED_APPS_KEY,
        "Facet",
        Some(r"Software\Facet\Capabilities"),
    );

    // Restoring an entry with `old = "1"` puts back `"1"`.
    journal.restore(&mut store, PRINT_SCREEN.id).unwrap();
    assert_eq!(
        store
            .read(KEYBOARD_KEY, "PrintScreenKeyForSnippingEnabled")
            .as_deref(),
        Some("1")
    );
    assert_eq!(journal.recorded(PRINT_SCREEN.id), None);

    // Restoring an entry with absent `old` deletes the value.
    journal.restore(&mut store, STARTUP.id).unwrap();
    assert_eq!(store.read(RUN_KEY, "Facet"), None);
    assert_eq!(
        store.read(RUN_KEY, "OtherApp").as_deref(),
        Some(r#""D:\Other\app.exe""#)
    );

    // Reopen from disk to confirm the two restored entries were persisted as removed.
    drop(journal);
    let mut reopened = Journal::open(&tmp.file).unwrap();
    assert_eq!(reopened.pending().len(), 8);
    assert_eq!(reopened.recorded(PRINT_SCREEN.id), None);
    assert_eq!(reopened.recorded(STARTUP.id), None);

    // Restore the remaining entries through screenclip + notification + restore_all.
    screenclip::disable(&mut reopened, &mut store);
    notification::disable(&mut reopened, &mut store).unwrap();
    reopened.restore_all(&mut store).unwrap();

    assert!(reopened.pending().is_empty());
    assert!(Journal::open(&tmp.file).unwrap().pending().is_empty());

    // Only Windows' original PrtScn="1" and the unrelated third-party entry remain.
    let mut expected_store = MemoryStore::default();
    expected_store.write(RUN_KEY, "OtherApp", Some(r#""D:\Other\app.exe""#));
    expected_store.write(KEYBOARD_KEY, "PrintScreenKeyForSnippingEnabled", Some("1"));
    assert_eq!(store.values, expected_store.values);
}

#[test]
fn legacy_snip_journal_fixture_reconciles_and_preserves_shared_originals() {
    let tmp = TempJournal::new("legacy-snip");
    tmp.write(LEGACY_SNIP_JOURNAL);

    let mut journal = Journal::open(&tmp.file).unwrap();
    assert_eq!(journal.recorded("startup"), Some((RUN_KEY, "snip")));
    assert_eq!(
        journal.recorded("screenclip-registered-app"),
        Some((REGISTERED_APPS_KEY, "snip"))
    );

    let mut store = MemoryStore::default();
    store.write(KEYBOARD_KEY, "PrintScreenKeyForSnippingEnabled", Some("0"));
    store.write(
        ACTIVATOR_KEY,
        "",
        Some(r#""D:\Apps\snip\snip.exe" -ToastActivated"#),
    );
    store.write(RUN_KEY, "snip", Some(r#""D:\Apps\snip\snip.exe""#));
    store.write(
        r"HKCU\Software\Classes\snip.screenclip",
        "",
        Some("URL:snip"),
    );
    store.write(
        r"HKCU\Software\Classes\snip.screenclip",
        "URL Protocol",
        Some(""),
    );
    store.write(
        r"HKCU\Software\Classes\snip.screenclip\shell\open\command",
        "",
        Some(r#""D:\Apps\snip\snip.exe" --uri "%1""#),
    );
    store.write(
        r"HKCU\Software\snip\Capabilities",
        "ApplicationName",
        Some("snip"),
    );
    store.write(
        r"HKCU\Software\snip\Capabilities",
        "ApplicationDescription",
        Some("Screenshots"),
    );
    store.write(
        r"HKCU\Software\snip\Capabilities\URLAssociations",
        "ms-screenclip",
        Some("snip.screenclip"),
    );
    store.write(
        REGISTERED_APPS_KEY,
        "snip",
        Some(r"Software\snip\Capabilities"),
    );

    let restored = legacy::reconcile(&mut journal, &mut store).unwrap();
    assert_eq!(restored.len(), 8, "{restored:?}");
    assert_eq!(store.read(RUN_KEY, "snip"), None);
    assert_eq!(store.read(REGISTERED_APPS_KEY, "snip"), None);
    for key in legacy::LEGACY_KEYS {
        assert!(
            store.removed_empty_keys.iter().any(|k| k == key),
            "expected empty-key cleanup for {key}"
        );
    }

    // Shared entries whose key/value stayed the same survive with their originals intact.
    assert_eq!(
        journal.pending(),
        ["print-screen", "notification-activator"]
    );
    journal.restore_all(&mut store).unwrap();
    assert!(journal.pending().is_empty());
    assert_eq!(
        store
            .read(KEYBOARD_KEY, "PrintScreenKeyForSnippingEnabled")
            .as_deref(),
        Some("1")
    );
    assert_eq!(store.read(ACTIVATOR_KEY, ""), None);
}

#[test]
fn journal_open_handles_missing_and_rejects_corrupt_files_and_id_collisions() {
    let tmp = TempJournal::new("errors");

    // Missing file opens cleanly as an empty journal.
    let empty = Journal::open(&tmp.file).unwrap();
    assert!(empty.pending().is_empty());

    // Corrupt TOML is an error so recorded originals are never silently discarded.
    tmp.write("[[change]\nid = broken");
    assert!(Journal::open(&tmp.file).is_err());

    // Reusing a recorded id for a different key or value is refused without touching the store.
    tmp.write(V013_FACET_JOURNAL);
    let mut journal = Journal::open(&tmp.file).unwrap();
    let mut store = MemoryStore::default();
    store.write(RUN_KEY, "OtherValue", Some("keep"));
    assert!(
        journal
            .change(
                &mut store,
                STARTUP.id,
                RUN_KEY,
                "OtherValue",
                Some("overwrite")
            )
            .is_err()
    );
    assert_eq!(store.read(RUN_KEY, "OtherValue").as_deref(), Some("keep"));
}
