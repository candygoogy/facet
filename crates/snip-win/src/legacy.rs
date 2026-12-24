//! What the copy installed under the working name "snip" left, and how Facet takes it over
//! (the rename plan, section 3).
//!
//! Two steps, in this order, both before Facet changes anything:
//! 1. [`migrate_folder`]: `%APPDATA%\snip` and `%LOCALAPPDATA%\snip` become `...\Facet`, by
//!    one rename each. Before anything reads the data folder (`ran_before` looks for its
//!    `logs`, the journal is opened from it): a Core that found no folder would take the
//!    upgrade for a fresh install and record snip's values as Windows' originals.
//!    Only a folder that holds the old copy's own files ([`is_ours`]): any other program may
//!    keep its data in a folder of that name.
//! 2. [`reconcile`]: the journal entries recorded under snip's key or value names (the
//!    startup entry, the `ms-screenclip:` handler) are put back to their recorded originals
//!    and dropped, and snip's emptied keys removed. Before Core writes any Windows setting:
//!    the Facet names are then written fresh, and their first change records the value there
//!    now, which is Windows' original. Entries whose key did not change (PrtScn, the
//!    notification's activator) are not touched, so their original survives byte for byte.

use std::path::Path;
use std::time::Duration;

use crate::{Journal, Store, WinError};
use crate::{footprint, notification, screenclip};

/// Core's single-instance name. Kept from snip on purpose: an old snip Core and Facet's
/// share it, so the two never run at once, and the installer's `CoreMutex` sees either.
pub const CORE_INSTANCE: &str = "snip";

/// How often a rename the system refuses (a file in the folder held open) is tried.
const MOVE_TRIES: u32 = 5;
/// The wait between two tries.
const MOVE_GAP: Duration = Duration::from_millis(200);

/// What [`migrate_folder`] found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderMove {
    /// No old folder (the usual case, after the first start), or one of that name that is
    /// another program's ([`is_ours`]): nothing to do.
    Nothing,
    /// The old folder is the new one now.
    Moved,
    /// The old folder could not be renamed (a file in it held open): this run uses the old
    /// folder, and the next start tries again. The new folder is never made beside an old
    /// one that holds a journal. The text is the system's reason.
    UseOld(String),
    /// Both folders exist and the new one holds something: no merge (two journals cannot
    /// tell which holds Windows' originals). The new one is used; the old one is left as it
    /// is, for a person to look at.
    Conflict,
}

impl FolderMove {
    /// The folder to use this run.
    pub fn folder<'a>(&self, old: &'a Path, new: &'a Path) -> &'a Path {
        match self {
            FolderMove::UseOld(_) => old,
            _ => new,
        }
    }
}

/// Whether the folder `dir` of the old name is the copy named snip's: it holds that copy's
/// settings file or its journal ([`holds_journal`]). The installer's uninstaller looks for
/// the same (`OldSettingsDir` and `OldDataDir` in `installer/snip.iss`).
pub fn is_ours(dir: &Path) -> bool {
    holds_settings(dir) || holds_journal(dir)
}

/// Whether `dir` holds a settings file of Facet's: `settings.toml` in which at least one of
/// Facet's keys has a value Facet takes, and at least as many do as keys or whole sections
/// are wrong. One value an older version wrote and this one refuses costs nobody the rest of
/// their settings.
fn holds_settings(dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join("settings.toml")) else {
        return false;
    };
    let known = snip_settings::to_toml(&snip_settings::Settings::default());
    let (Ok(reading), Ok(file), Ok(known)) = (
        snip_settings::read(&text),
        text.parse::<toml::Table>(),
        known.parse::<toml::Table>(),
    ) else {
        return false;
    };
    let good: usize = known
        .iter()
        .filter_map(|(section, keys)| {
            let set = file.get(section)?.as_table()?;
            let taken = |key: &str| !reading.wrong.contains(&format!("{section}.{key}"));
            Some(
                keys.as_table()?
                    .keys()
                    .filter(|k| set.contains_key(*k) && taken(k))
                    .count(),
            )
        })
        .sum();
    good > 0 && good >= reading.wrong.len()
}

/// Whether `dir` holds a journal of Facet's: `journal.toml` under its heading (also when
/// the rest is damaged, so that its old values are never passed over in silence), or with
/// an entry of an id Facet records.
pub fn holds_journal(dir: &Path) -> bool {
    let file = dir.join("journal.toml");
    let Ok(text) = std::fs::read_to_string(&file) else {
        return false;
    };
    JOURNAL_HEADINGS.iter().any(|h| text.starts_with(h))
        || Journal::open(&file)
            .is_ok_and(|j| targets().iter().any(|(id, ..)| j.recorded(id).is_some()))
}

/// How the journal file starts: as snip wrote it, and as Facet does.
const JOURNAL_HEADINGS: [&str; 2] = [
    "# Windows settings snip has changed",
    "# Windows settings Facet has changed",
];

/// Moves the folder `old` (snip's) to `new` (Facet's), once. Idempotent: with `old` gone it
/// only looks (one metadata call). An `old` that is another program's ([`is_ours`]) stays as
/// it is. With both present, `new` is used and nothing moves, unless
/// `new` is an empty folder (removed first, then the move goes ahead). Two programs moving
/// at once is harmless: the one that finds `old` gone reports [`FolderMove::Nothing`].
pub fn migrate_folder(old: &Path, new: &Path) -> FolderMove {
    migrate_folder_tries(old, new, MOVE_TRIES, MOVE_GAP)
}

fn migrate_folder_tries(old: &Path, new: &Path, tries: u32, gap: Duration) -> FolderMove {
    // The usual start: one metadata call.
    if !old.is_dir() || !is_ours(old) {
        return FolderMove::Nothing;
    }
    if new.exists() {
        // An empty folder holds nothing to lose (fails harmlessly when it is not empty).
        let _ = std::fs::remove_dir(new);
        if new.exists() {
            return FolderMove::Conflict;
        }
    }
    let mut reason = String::new();
    for attempt in 0..tries {
        match std::fs::rename(old, new) {
            Ok(()) => return FolderMove::Moved,
            // Another program (Core or the windows helper) moved it first.
            Err(_) if !old.exists() && new.is_dir() => return FolderMove::Nothing,
            Err(e) => reason = e.to_string(),
        }
        if attempt + 1 < tries {
            std::thread::sleep(gap);
        }
    }
    FolderMove::UseOld(reason)
}

/// The folder a running Core uses, without moving anything: `old` while it exists, is
/// snip's ([`is_ours`]) and `new` does not exist, else `new`. For the windows helper while
/// Core holds the instance.
pub fn current<'a>(old: &'a Path, new: &'a Path) -> &'a Path {
    if old.is_dir() && !new.exists() && is_ours(old) {
        old
    } else {
        new
    }
}

/// snip's keys of the `ms-screenclip:` handler, deepest first: each goes once it is empty.
pub const LEGACY_KEYS: [&str; 7] = [
    r"HKCU\Software\Classes\snip.screenclip\shell\open\command",
    r"HKCU\Software\Classes\snip.screenclip\shell\open",
    r"HKCU\Software\Classes\snip.screenclip\shell",
    r"HKCU\Software\Classes\snip.screenclip",
    r"HKCU\Software\snip\Capabilities\URLAssociations",
    r"HKCU\Software\snip\Capabilities",
    r"HKCU\Software\snip",
];

/// The values snip wrote under names Facet no longer uses (key, value name), for the
/// registry snapshot.
const LEGACY_VALUES: [(&str, &str); 8] = [
    (
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
        "snip",
    ),
    (r"HKCU\Software\Classes\snip.screenclip", ""),
    (r"HKCU\Software\Classes\snip.screenclip", "URL Protocol"),
    (
        r"HKCU\Software\Classes\snip.screenclip\shell\open\command",
        "",
    ),
    (r"HKCU\Software\snip\Capabilities", "ApplicationName"),
    (r"HKCU\Software\snip\Capabilities", "ApplicationDescription"),
    (
        r"HKCU\Software\snip\Capabilities\URLAssociations",
        "ms-screenclip",
    ),
    (r"HKCU\Software\RegisteredApplications", "snip"),
];

/// snip's values and keys, for the registry snapshot: a snapshot then shows them going.
pub(crate) fn footprint(fp: &mut footprint::Footprint) {
    for (key, value) in LEGACY_VALUES {
        fp.value(key, value);
    }
    for key in LEGACY_KEYS {
        fp.key(key);
    }
}

/// Every (journal id, key, value) today's code writes.
fn targets() -> Vec<(&'static str, &'static str, &'static str)> {
    let mut t: Vec<_> = [footprint::PRINT_SCREEN, footprint::STARTUP]
        .iter()
        .map(|s| (s.id, s.key, s.value))
        .collect();
    t.extend(screenclip::targets());
    t.extend(notification::targets());
    t
}

/// Takes over snip's journal entries (see the module text): every id recorded for a key or
/// value other than the one today's code writes is restored (its recorded original put
/// back) and dropped, then snip's emptied keys go. Returns the ids restored. Goes on after
/// a failure and returns the first one; an id that did not restore stays recorded, and
/// Core's later change of it is refused (logged), so the Facet value is not written over
/// an unknown original.
pub fn reconcile(journal: &mut Journal, store: &mut dyn Store) -> Result<Vec<String>, WinError> {
    let mut restored = Vec::new();
    let mut first_error = None;
    for (id, key, value) in targets() {
        let moved = journal
            .recorded(id)
            .is_some_and(|(k, v)| !k.eq_ignore_ascii_case(key) || !v.eq_ignore_ascii_case(value));
        if !moved {
            continue;
        }
        match journal.restore(store, id) {
            Ok(()) => restored.push(id.to_owned()),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    if !restored.is_empty() {
        remove_legacy_keys(store);
    }
    first_error.map_or(Ok(restored), Err)
}

/// Removes snip's keys that are empty, as [`reconcile`] does; for the uninstaller's
/// cleanup, which may run before Facet ever started.
pub fn remove_legacy_keys(store: &mut dyn Store) {
    for key in LEGACY_KEYS {
        store.remove_empty_key(key);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::collections::BTreeMap;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;

    /// A folder of its own for each test, under the workspace target folder on D:, removed
    /// when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(test: &str) -> Self {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/tmp")
                .join(format!("snip-win-legacy-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
        fn old(&self) -> PathBuf {
            self.0.join("snip")
        }
        fn new_dir(&self) -> PathBuf {
            self.0.join("Facet")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const JOURNAL: &str = "[[change]]\nid = \"print-screen\"\nkey = 'k'\nvalue = 'v'\n";

    /// A data folder as snip leaves it.
    fn fill(dir: &Path, journal: &str) {
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("journal.toml"), journal).unwrap();
        std::fs::write(dir.join("logs").join("snip.2026-11-30.log"), "a line\n").unwrap();
    }

    fn read(dir: &Path) -> (String, String) {
        (
            std::fs::read_to_string(dir.join("journal.toml")).unwrap(),
            std::fs::read_to_string(dir.join("logs").join("snip.2026-11-30.log")).unwrap(),
        )
    }

    fn quick(old: &Path, new: &Path) -> FolderMove {
        migrate_folder_tries(old, new, 2, Duration::from_millis(10))
    }

    #[test]
    fn the_old_folder_moves_whole_and_a_second_call_does_nothing() {
        let t = TempDir::new("moves");
        fill(&t.old(), JOURNAL);
        let before = read(&t.old());
        assert_eq!(quick(&t.old(), &t.new_dir()), FolderMove::Moved);
        assert!(!t.old().exists());
        assert_eq!(read(&t.new_dir()), before);
        assert_eq!(quick(&t.old(), &t.new_dir()), FolderMove::Nothing);
        assert_eq!(read(&t.new_dir()), before);
    }

    #[test]
    fn with_no_old_folder_nothing_is_made_or_touched() {
        let t = TempDir::new("neither");
        assert_eq!(quick(&t.old(), &t.new_dir()), FolderMove::Nothing);
        assert!(!t.old().exists() && !t.new_dir().exists());
        fill(&t.new_dir(), JOURNAL);
        let before = read(&t.new_dir());
        assert_eq!(quick(&t.old(), &t.new_dir()), FolderMove::Nothing);
        assert_eq!(read(&t.new_dir()), before);
        assert!(!t.old().exists());
    }

    /// Any program may keep its data in a folder named snip, also with files of the same
    /// names.
    #[test]
    fn another_program_s_folder_of_the_old_name_stays_untouched() {
        for (file, text) in [
            ("notes.db", "theirs"),
            ("settings.toml", "[general]\nlanguage = 'en'\n"),
            ("settings.toml", "not a settings file"),
            // One key of the same name is no proof when the others are wrong for Facet.
            (
                "settings.toml",
                "[general]\npaused = true\ntray_icon = 'theirs.ico'\n[recording]\nfps = 25\n",
            ),
            ("journal.toml", "title = 'my days'\n"),
            (
                "journal.toml",
                "[[change]]\nid = 'x'\nkey = 'k'\nvalue = 'v'\n",
            ),
        ] {
            let t = TempDir::new("foreign");
            std::fs::create_dir_all(t.old().join("logs")).unwrap();
            std::fs::write(t.old().join(file), text).unwrap();
            let moved = quick(&t.old(), &t.new_dir());
            assert_eq!(moved, FolderMove::Nothing, "{file}: {text}");
            assert_eq!(moved.folder(&t.old(), &t.new_dir()), t.new_dir());
            assert_eq!(current(&t.old(), &t.new_dir()), t.new_dir());
            assert_eq!(std::fs::read_to_string(t.old().join(file)).unwrap(), text);
            assert!(!t.new_dir().exists());
        }
    }

    #[test]
    fn a_settings_folder_and_a_damaged_journal_of_ours_are_still_taken_over() {
        for (file, text) in [
            (
                "settings.toml",
                "[general]\nfirst_run_done = true\n".to_owned(),
            ),
            // A whole section that is wrong, and one good key.
            (
                "settings.toml",
                "recording = 1\n[screenshots]\nauto_save = false\n".to_owned(),
            ),
            // One value of an older version that is wrong now.
            (
                "settings.toml",
                "[general]\npaused = true\n[screenshots]\nauto_save = false\n[recording]\nfps = 50\n"
                    .to_owned(),
            ),
            (
                "settings.toml",
                snip_settings::to_toml(&snip_settings::Settings::default()),
            ),
            (
                "journal.toml",
                "# Windows settings snip has changed, with their old values.\n[[cha".to_owned(),
            ),
        ] {
            let t = TempDir::new("ours");
            std::fs::create_dir_all(t.old()).unwrap();
            std::fs::write(t.old().join(file), &text).unwrap();
            assert_eq!(quick(&t.old(), &t.new_dir()), FolderMove::Moved, "{text}");
            assert_eq!(
                std::fs::read_to_string(t.new_dir().join(file)).unwrap(),
                text
            );
        }
    }

    #[test]
    fn two_journals_are_never_merged() {
        let t = TempDir::new("conflict");
        let other = JOURNAL.replace("print-screen", "startup");
        fill(&t.old(), JOURNAL);
        fill(&t.new_dir(), &other);
        let (old_before, new_before) = (read(&t.old()), read(&t.new_dir()));
        let outcome = quick(&t.old(), &t.new_dir());
        assert_eq!(outcome, FolderMove::Conflict);
        assert_eq!(outcome.folder(&t.old(), &t.new_dir()), t.new_dir());
        assert_eq!(read(&t.old()), old_before);
        assert_eq!(read(&t.new_dir()), new_before);
    }

    #[test]
    fn an_empty_new_folder_does_not_block_the_move() {
        let t = TempDir::new("empty-new");
        fill(&t.old(), JOURNAL);
        let before = read(&t.old());
        std::fs::create_dir_all(t.new_dir()).unwrap();
        assert_eq!(quick(&t.old(), &t.new_dir()), FolderMove::Moved);
        assert_eq!(read(&t.new_dir()), before);
        assert!(!t.old().exists());
    }

    #[test]
    fn a_file_held_open_keeps_the_old_folder_in_use() {
        let t = TempDir::new("held");
        fill(&t.old(), JOURNAL);
        // As a running snip Core holds its log, but without delete sharing, which a rename
        // of the folder needs.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ
            .open(t.old().join("journal.toml"))
            .unwrap();
        let outcome = quick(&t.old(), &t.new_dir());
        assert!(matches!(outcome, FolderMove::UseOld(_)), "{outcome:?}");
        assert_eq!(outcome.folder(&t.old(), &t.new_dir()), t.old());
        assert!(!t.new_dir().exists());
        assert_eq!(current(&t.old(), &t.new_dir()), t.old());
        drop(held);
        assert_eq!(quick(&t.old(), &t.new_dir()), FolderMove::Moved);
        assert_eq!(current(&t.old(), &t.new_dir()), t.new_dir());
    }

    // ---------- reconcile ----------

    /// A store in memory that also records which keys were asked to go.
    #[derive(Debug, Clone, Default, PartialEq)]
    struct FakeStore {
        values: BTreeMap<(String, String), String>,
        removed: Vec<String>,
    }

    impl Store for FakeStore {
        fn read(&self, key: &str, value: &str) -> Option<String> {
            self.values
                .get(&(key.to_owned(), value.to_owned()))
                .cloned()
        }
        fn write(&mut self, key: &str, value: &str, data: Option<&str>) {
            let k = (key.to_owned(), value.to_owned());
            match data {
                Some(d) => self.values.insert(k, d.to_owned()),
                None => self.values.remove(&k),
            };
        }
        fn remove_empty_key(&mut self, key: &str) {
            self.removed.push(key.to_owned());
        }
    }

    const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const KEYBOARD: &str = r"HKCU\Control Panel\Keyboard";
    const SERVER: &str =
        r"HKCU\Software\Classes\CLSID\{03240D39-C68C-440E-973A-E2E941704E6B}\LocalServer32";
    const OLD_EXE: &str = r"C:\Users\u\AppData\Local\Programs\snip\snip.exe";
    const NEW_EXE: &str = r"C:\Users\u\AppData\Local\Programs\Facet\facet.exe";

    /// The user's journal as snip wrote it (its ten entries, in its order), with
    /// PrtScn's original given as "1" to show that originals survive.
    fn snip_journal() -> String {
        let entries: [(&str, &str, &str, Option<&str>); 10] = [
            ("startup", RUN, "snip", None),
            (
                "print-screen",
                KEYBOARD,
                "PrintScreenKeyForSnippingEnabled",
                Some("1"),
            ),
            ("notification-activator", SERVER, "", None),
            ("screenclip-class", LEGACY_KEYS[3], "", None),
            (
                "screenclip-url-protocol",
                LEGACY_KEYS[3],
                "URL Protocol",
                None,
            ),
            ("screenclip-command", LEGACY_KEYS[0], "", None),
            (
                "screenclip-app-name",
                LEGACY_KEYS[5],
                "ApplicationName",
                None,
            ),
            (
                "screenclip-app-description",
                LEGACY_KEYS[5],
                "ApplicationDescription",
                None,
            ),
            (
                "screenclip-url-association",
                LEGACY_KEYS[4],
                "ms-screenclip",
                None,
            ),
            (
                "screenclip-registered-app",
                r"HKCU\Software\RegisteredApplications",
                "snip",
                None,
            ),
        ];
        let mut text = String::from("# Windows settings snip has changed.\n\n");
        for (id, key, value, old) in entries {
            text.push_str(&format!(
                "[[change]]\nid = \"{id}\"\nkey = '{key}'\nvalue = '{value}'\n"
            ));
            if let Some(old) = old {
                text.push_str(&format!("old = '{old}'\n"));
            }
            text.push('\n');
        }
        text
    }

    /// Windows before snip: PrtScn on, other programs' entries beside snip's.
    fn before_snip() -> FakeStore {
        let mut s = FakeStore::default();
        s.write(KEYBOARD, "PrintScreenKeyForSnippingEnabled", Some("1"));
        s.write(RUN, "Other", Some(r#""D:\Other\other.exe""#));
        s.write(
            r"HKCU\Software\RegisteredApplications",
            "Other",
            Some(r"Software\Other\Capabilities"),
        );
        s
    }

    /// What snip's installed copy left in Windows: every value of [`LEGACY_VALUES`] and the
    /// two whose keys stay.
    fn after_snip() -> FakeStore {
        let mut s = before_snip();
        s.write(KEYBOARD, "PrintScreenKeyForSnippingEnabled", Some("0"));
        s.write(SERVER, "", Some(&format!("\"{OLD_EXE}\" -ToastActivated")));
        for (key, value) in LEGACY_VALUES {
            s.write(key, value, Some("snip's data"));
        }
        s
    }

    #[test]
    fn after_reconcile_uninstalling_facet_puts_windows_back_as_before_snip() {
        let t = TempDir::new("reconcile");
        let file = t.0.join("journal.toml");
        std::fs::write(&file, snip_journal()).unwrap();
        let mut store = after_snip();
        let mut journal = Journal::open(&file).unwrap();

        let restored = reconcile(&mut journal, &mut store).unwrap();
        assert_eq!(restored.len(), 8, "{restored:?}");
        for (key, value) in LEGACY_VALUES {
            assert_eq!(store.read(key, value), None, "{key}\\{value}");
        }
        for key in LEGACY_KEYS {
            assert!(store.removed.iter().any(|k| k == key), "{key} not removed");
        }
        assert_eq!(
            journal.pending(),
            ["print-screen", "notification-activator"]
        );

        // Core starts with everything on, under Facet's names.
        assert!(!matches!(
            screenclip::enable(&mut journal, &mut store, NEW_EXE),
            screenclip::AlwaysStatus::Failed(_)
        ));
        notification::enable(&mut journal, &mut store, NEW_EXE).unwrap();
        let startup = footprint::STARTUP;
        journal
            .change(
                &mut store,
                startup.id,
                startup.key,
                startup.value,
                Some(&format!("\"{NEW_EXE}\"")),
            )
            .unwrap();
        // Reopened, as the next start or the uninstaller finds it.
        drop(journal);
        let mut journal = Journal::open(&file).unwrap();
        assert!(reconcile(&mut journal, &mut store).unwrap().is_empty());

        // The uninstaller's cleanup.
        screenclip::disable(&mut journal, &mut store);
        notification::disable(&mut journal, &mut store).unwrap();
        journal.restore_all(&mut store).unwrap();
        remove_legacy_keys(&mut store);
        assert!(journal.pending().is_empty());
        assert_eq!(store.values, before_snip().values);
    }
}
