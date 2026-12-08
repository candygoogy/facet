//! Stateful property tests for `snip_win::Journal` using an in-memory mock `Store`
//! (never touches the real Windows registry).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use proptest::prelude::*;
use snip_win::{Journal, Store, TestRegistryStore};

const SLOT_COUNT: usize = 6;
const SLOTS: [(&str, &str, &str); SLOT_COUNT] = [
    (
        "slot-0",
        r"HKCU\Control Panel\Keyboard",
        "PrintScreenKeyForSnippingEnabled",
    ),
    (
        "slot-1",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
        "Facet",
    ),
    ("slot-2", r"HKCU\Software\Classes\Facet.screenclip", ""),
    (
        "slot-3",
        r"HKCU\Software\Classes\Facet.screenclip",
        "URL Protocol",
    ),
    (
        "slot-4",
        r"HKCU\Software\Facet\Capabilities",
        "ApplicationName",
    ),
    ("slot-5", r"HKCU\Software\RegisteredApplications", "Facet"),
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MockStore(BTreeMap<(String, String), String>);

impl Store for MockStore {
    fn read(&self, key: &str, value: &str) -> Option<String> {
        self.0.get(&(key.to_owned(), value.to_owned())).cloned()
    }

    fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
        let k = (key.to_owned(), value.to_owned());
        match data {
            Some(d) => {
                self.0.insert(k, d.to_owned());
            }
            None => {
                self.0.remove(&k);
            }
        }
    }
}

/// A store that refuses writes (leaving its state untouched), modeling a store write failure
/// after the journal has already persisted the old value to disk.
struct RejectingStore(MockStore);

impl Store for RejectingStore {
    fn read(&self, key: &str, value: &str) -> Option<String> {
        self.0.read(key, value)
    }

    fn write(&mut self, _key: &str, _value: &str, _data: Option<&str>) {
        // Intentionally refuse the write.
    }
}

/// Per-case temporary journal file under `CARGO_TARGET_TMPDIR` (on D:), deleted on drop.
struct TempJournal {
    dir: PathBuf,
    file: PathBuf,
}

impl TempJournal {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "snip-journal-props-{prefix}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("journal.toml");
        TempJournal { dir, file }
    }
}

impl Drop for TempJournal {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Printable ASCII/Unicode values (including quotes, backslashes, spaces, and empty strings)
/// representing realistic registry text and numeric values.
fn reg_value() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(String::new()),
        Just("0".to_owned()),
        Just("1".to_owned()),
        Just(r#""D:\Tools\Facet\facet.exe" --uri "%1""#.to_owned()),
        "[ -~]{0,40}",
        "[^\\x00-\\x1f\\x7f]{0,32}",
    ]
}

#[derive(Debug, Clone)]
enum JournalOp {
    Write { slot: usize, val: String },
    Delete { slot: usize },
    RestoreOne { slot: usize },
    Reload,
}

fn journal_op() -> impl Strategy<Value = JournalOp> {
    prop_oneof![
        4 => (0..SLOT_COUNT, reg_value()).prop_map(|(slot, val)| JournalOp::Write { slot, val }),
        2 => (0..SLOT_COUNT).prop_map(|slot| JournalOp::Delete { slot }),
        2 => (0..SLOT_COUNT).prop_map(|slot| JournalOp::RestoreOne { slot }),
        2 => Just(JournalOp::Reload),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Core stateful invariant: after any sequence of writes, overwrites, deletes, individual
    /// restores, and journal reloads from disk (simulating crash/restart), `restore_all` returns
    /// the mock registry to its exact initial state byte-for-byte.
    #[test]
    fn stateful_operations_and_reloads_restore_exact_initial_state(
        initial_vals in prop::array::uniform6(prop::option::of(reg_value())),
        extra_untouched in prop::option::of(reg_value()),
        ops in prop::collection::vec(journal_op(), 1..=25),
    ) {
        let temp = TempJournal::new("stateful");
        let mut store = MockStore::default();
        for (i, maybe_val) in initial_vals.iter().enumerate() {
            let (_, key, val_name) = SLOTS[i];
            store.write(key, val_name, maybe_val.as_deref());
        }
        if let Some(ref untouched) = extra_untouched {
            store.write(r"HKCU\Software\OtherApp", "KeepMe", Some(untouched));
        }
        let initial_store = store.clone();

        let mut journal = Journal::open(&temp.file).unwrap();
        let mut expected_pending: BTreeSet<String> = BTreeSet::new();

        for op in ops {
            match op {
                JournalOp::Write { slot, val } => {
                    let (id, key, val_name) = SLOTS[slot];
                    journal.change(&mut store, id, key, val_name, Some(&val)).unwrap();
                    expected_pending.insert(id.to_owned());
                    let current = store.read(key, val_name);
                    prop_assert_eq!(current.as_deref(), Some(val.as_str()));
                    prop_assert_eq!(journal.recorded(id), Some((key, val_name)));
                }
                JournalOp::Delete { slot } => {
                    let (id, key, val_name) = SLOTS[slot];
                    journal.change(&mut store, id, key, val_name, None).unwrap();
                    expected_pending.insert(id.to_owned());
                    prop_assert_eq!(store.read(key, val_name), None);
                    prop_assert_eq!(journal.recorded(id), Some((key, val_name)));
                }
                JournalOp::RestoreOne { slot } => {
                    let (id, key, val_name) = SLOTS[slot];
                    journal.restore(&mut store, id).unwrap();
                    expected_pending.remove(id);
                    prop_assert_eq!(store.read(key, val_name), initial_vals[slot].clone());
                    prop_assert_eq!(journal.recorded(id), None);
                }
                JournalOp::Reload => {
                    drop(journal);
                    journal = Journal::open(&temp.file).unwrap();
                    let actual_pending: BTreeSet<String> = journal.pending().into_iter().collect();
                    prop_assert_eq!(actual_pending, expected_pending.clone());
                }
            }
        }

        // Restore everything and verify exact equality with the initial store.
        journal.restore_all(&mut store).unwrap();
        prop_assert_eq!(&store, &initial_store);
        prop_assert!(journal.pending().is_empty());

        // Reloading after `restore_all` must also show an empty journal.
        drop(journal);
        let reopened = Journal::open(&temp.file).unwrap();
        prop_assert!(reopened.pending().is_empty());
    }

    /// Write-ahead invariant: when the store fails to accept the new value, `change` returns
    /// `Err`, yet the old value is already durably recorded in the journal file so a later reload
    /// and `restore_all` puts the store back to its exact initial state.
    #[test]
    fn write_ahead_persists_old_value_even_when_store_rejects_write(
        slot in 0..SLOT_COUNT,
        initial in prop::option::of(reg_value()),
        attempted in prop::option::of(reg_value()),
    ) {
        prop_assume!(initial != attempted);
        let temp = TempJournal::new("wal");
        let (id, key, val_name) = SLOTS[slot];

        let mut base = MockStore::default();
        base.write(key, val_name, initial.as_deref());
        let expected_initial = base.clone();

        let mut rejecting = RejectingStore(base);
        let mut journal = Journal::open(&temp.file).unwrap();
        let res = journal.change(&mut rejecting, id, key, val_name, attempted.as_deref());
        prop_assert!(res.is_err());

        // Even if the store had been partially mutated externally before crashing, reloading the
        // journal and calling `restore_all` recovers the exact initial state.
        drop(journal);
        let mut recovered = rejecting.0;
        recovered.write(key, val_name, attempted.as_deref());
        let mut reopened = Journal::open(&temp.file).unwrap();
        prop_assert_eq!(reopened.pending(), vec![id.to_owned()]);
        reopened.restore_all(&mut recovered).unwrap();
        prop_assert_eq!(recovered, expected_initial);
        prop_assert!(reopened.pending().is_empty());
    }

    /// Reusing a recorded journal `id` for a different `(key, value)` is always rejected without
    /// modifying either the store or the recorded mapping.
    #[test]
    fn id_conflict_is_rejected_without_side_effects(
        slot_a in 0..SLOT_COUNT,
        slot_b in 0..SLOT_COUNT,
        val_a in prop::option::of(reg_value()),
        val_b in prop::option::of(reg_value()),
    ) {
        prop_assume!(slot_a != slot_b);
        let temp = TempJournal::new("conflict");
        let (id, key_a, name_a) = SLOTS[slot_a];
        let (_, key_b, name_b) = SLOTS[slot_b];

        let mut store = MockStore::default();
        let mut journal = Journal::open(&temp.file).unwrap();
        journal.change(&mut store, id, key_a, name_a, val_a.as_deref()).unwrap();
        let before = store.clone();

        let err = journal.change(&mut store, id, key_b, name_b, val_b.as_deref());
        prop_assert!(err.is_err());
        prop_assert_eq!(store, before);
        prop_assert_eq!(journal.recorded(id), Some((key_a, name_a)));
    }

    /// `TestRegistryStore::new` always constrains its root under `HKCU\Software\snip-test\` with
    /// a non-empty safe suffix, regardless of arbitrary Unicode/separator input.
    #[test]
    fn test_registry_store_root_is_always_contained(tag in "\\PC{0,64}") {
        let store = TestRegistryStore::new(&tag);
        let prefix = format!(r"{}\", TestRegistryStore::PARENT);
        let suffix = store.root().strip_prefix(&prefix);
        prop_assert!(suffix.is_some(), "root escaped parent: {:?}", store.root());
        let suffix = suffix.unwrap();
        prop_assert!(!suffix.is_empty());
        prop_assert!(
            suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "unsafe chars in suffix: {suffix:?}"
        );
    }
}
