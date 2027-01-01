//! Earlier Facet versions could write to `%APPDATA%\snip` or `%LOCALAPPDATA%\snip`
//! after a failed rename. Recover those folders before checking for an earlier run
//! or opening the journal. Other programs may use the same names.

use std::path::Path;
use std::time::Duration;

use crate::{Journal, footprint, notification, screenclip};

/// Core's single-instance name must match the installer's `CoreMutex`.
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

/// A fallback folder must contain Facet's settings or journal.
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
    text.starts_with("# Windows settings Facet has changed")
        || Journal::open(&file)
            .is_ok_and(|j| targets().iter().any(|(id, ..)| j.recorded(id).is_some()))
}

/// Moves the folder `old` to `new` (Facet's), once. Idempotent: with `old` gone it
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
/// Facet's ([`is_ours`]) and `new` does not exist, else `new`. For the windows helper while
/// Core holds the instance.
pub fn current<'a>(old: &'a Path, new: &'a Path) -> &'a Path {
    if old.is_dir() && !new.exists() && is_ours(old) {
        old
    } else {
        new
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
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
                "# Windows settings Facet has changed, with their old values.\n[[cha".to_owned(),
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
}
