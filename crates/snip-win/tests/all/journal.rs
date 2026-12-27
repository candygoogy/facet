//! The journal over the real registry, only under `HKCU\Software\snip-test`.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use snip_win::{Journal, RegistryStore, Store, TestRegistryStore, screenclip};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_BINARY, RRF_RT_ANY, RegCloseKey, RegDeleteKeyW,
    RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
};
use windows::core::PCWSTR;

const PARENT: &str = r"Software\snip-test";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn hkcu_key_exists(subkey: &str) -> bool {
    let name = wide(subkey);
    let mut key = HKEY::default();
    // SAFETY: the name is NUL-terminated; the key is closed right away.
    unsafe {
        let opened = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(name.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        ) == ERROR_SUCCESS;
        if opened {
            let _ = RegCloseKey(key);
        }
        opened
    }
}

/// A registry key and a journal file of their own for one test. Dropping it deletes the
/// key, `HKCU\Software\snip-test` too if this test created it, and the file.
struct Sandbox {
    subkey: String,
    parent_existed: bool,
    dir: PathBuf,
}

impl Sandbox {
    fn new(test: &str) -> Self {
        let tag = format!("win-journal-{}-{test}", std::process::id());
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("snip-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        Sandbox {
            subkey: format!(r"{PARENT}\{tag}"),
            parent_existed: hkcu_key_exists(PARENT),
            dir,
        }
    }

    fn key(&self) -> String {
        format!(r"HKCU\{}", self.subkey)
    }

    fn journal(&self) -> Journal {
        Journal::open(&self.dir.join("journal.toml")).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let sub = wide(&self.subkey);
        let parent = wide(PARENT);
        // SAFETY: the names are NUL-terminated. Only keys under snip-test are deleted, and
        // the parent only if this test created it; RegDeleteKeyW fails while another
        // test's key is still under it.
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(sub.as_ptr()));
            if !self.parent_existed {
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(parent.as_ptr()));
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Putting a value back leaves no key behind that was not there before, and keeps one that
/// was, empty or not. Holds after a restart too.
#[test]
fn a_key_the_change_made_goes_with_it() {
    let sandbox = Sandbox::new("new-key");
    let mut store = RegistryStore;
    let keys = ["Made", "Shared", "Empty"].map(|k| format!(r"{}\{k}", sandbox.key()));
    let [_, shared, empty] = &keys;
    store.write(empty, "x", Some("1"));
    store.write(empty, "x", None);
    let mut journal = sandbox.journal();
    for key in &keys {
        for data in ["on", "again"] {
            journal
                .change(&mut store, key, key, "Facet", Some(data))
                .unwrap();
        }
    }
    store.write(shared, "Other", Some("theirs"));
    sandbox.journal().restore_all(&mut store).unwrap();
    assert_eq!(keys.map(|k| store.has_key(&k)), [false, true, true]);
}

#[test]
fn an_unsupported_original_refuses_the_whole_registration() {
    let sandbox = Sandbox::new("unsupported");
    let mut store = TestRegistryStore::new(sandbox.subkey.rsplit('\\').next().unwrap());
    assert_eq!(store.root(), sandbox.key());
    // The last of the seven values. None of the preceding ones may be written either.
    let key = wide(&format!(
        r"{}\Software\RegisteredApplications",
        sandbox.subkey
    ));
    let name = wide("Facet");
    let data = [1u8, 2, 3];
    // SAFETY: NUL-terminated test names and a live three-byte buffer.
    let result = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            REG_BINARY.0,
            Some(data.as_ptr().cast()),
            data.len() as u32,
        )
    };
    assert_eq!(result, ERROR_SUCCESS);
    let mut journal = sandbox.journal();
    assert!(matches!(
        screenclip::enable(&mut journal, &mut store, "test.exe"),
        screenclip::AlwaysStatus::Failed(_)
    ));
    assert!(journal.pending().is_empty());
    assert!(sandbox.journal().pending().is_empty());
    assert!(!screenclip::is_registered(&store));
    let mut actual = [0u8; 3];
    let mut size = actual.len() as u32;
    let mut ty = REG_BINARY;
    // SAFETY: same names, and the buffer has exactly the size passed.
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_ANY,
            Some(&mut ty),
            Some(actual.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    assert_eq!(result, ERROR_SUCCESS);
    assert_eq!((ty, actual), (REG_BINARY, data));
}

#[test]
fn registry_change_then_restore_puts_back_absent() {
    let sandbox = Sandbox::new("absent");
    let key = sandbox.key();
    let mut store = RegistryStore;
    let mut journal = sandbox.journal();
    journal
        .change(&mut store, "print-screen", &key, "Flag", Some("0"))
        .unwrap();
    assert_eq!(store.read(&key, "Flag").as_deref(), Some("0"));
    journal.restore(&mut store, "print-screen").unwrap();
    assert_eq!(store.read(&key, "Flag"), None);
    assert!(journal.pending().is_empty());
}

#[test]
fn registry_change_then_restore_puts_back_old_text() {
    let sandbox = Sandbox::new("text");
    let key = sandbox.key();
    let mut store = RegistryStore;
    store.write(&key, "snip", Some(r#""D:\old\snip.exe""#));
    let mut journal = sandbox.journal();
    journal
        .change(
            &mut store,
            "startup",
            &key,
            "snip",
            Some(r#""D:\new\snip.exe""#),
        )
        .unwrap();
    assert_eq!(
        store.read(&key, "snip").as_deref(),
        Some(r#""D:\new\snip.exe""#)
    );
    journal.restore_all(&mut store).unwrap();
    assert_eq!(
        store.read(&key, "snip").as_deref(),
        Some(r#""D:\old\snip.exe""#)
    );
}
