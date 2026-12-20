//! The journal over the real registry, only under `HKCU\Software\snip-test`.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use snip_win::{Journal, RegistryStore, Store};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegDeleteKeyW, RegDeleteTreeW, RegOpenKeyExW,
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
