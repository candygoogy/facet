//! The one writer of the settings file, shared by Core and `snip-ui`.
//!
//! Each writer reads the file just before it writes, changes only its own keys line by
//! line, and writes the result to a temporary file in the same folder that it then renames
//! over the settings file, so a reader never sees half a file. The read-edit-rename runs
//! under a lock the two programs share (`crate::lock`), so neither renames a stale copy over
//! the other's keys. If both programs write the same key, the last write wins.

use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::{Settings, parse, remove_value, set_value};

/// How many times a refused rename is tried again, 20 ms apart.
const RENAME_RETRIES: u32 = 5;
const RENAME_PAUSE: Duration = Duration::from_millis(20);

/// One change to the settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Edit {
    /// `key = value` in `[section]`; `value` is TOML as written (`true`, `"hex"`).
    Set {
        /// The section, without brackets.
        section: &'static str,
        /// The key.
        key: &'static str,
        /// The value as TOML text.
        value: String,
    },
    /// The key's line removed: an optional key set back to none (`extra_screenshot`,
    /// `extra_record`).
    Remove {
        /// The section, without brackets.
        section: &'static str,
        /// The key.
        key: &'static str,
    },
}

/// Why the settings file was not written.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// The file exists but cannot be read (locked, not UTF-8); it is never replaced.
    #[error("the settings file exists but cannot be read: {0}")]
    Unreadable(std::io::Error),
    /// The edited text would not read back (or `ok` refused it); nothing was written.
    #[error("the settings file would not read back after the change")]
    WouldNotRead,
    /// The temporary file could not be written or renamed over the settings file.
    #[error("cannot write the settings file: {0}")]
    Io(std::io::Error),
}

/// Applies `edits` to the settings file at `path` and writes it atomically. The file is
/// read just before writing (a missing file counts as empty), every other line, comment and
/// unknown key stays, and the result must parse and satisfy `ok`, else nothing is written.
/// Returns the settings as written.
pub fn write_values(
    path: &Path,
    edits: &[Edit],
    ok: impl Fn(&Settings) -> bool,
) -> Result<Settings, WriteError> {
    let _lock = crate::lock::take(path);
    let mut text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(WriteError::Unreadable(e)),
    };
    for edit in edits {
        text = match edit {
            Edit::Set {
                section,
                key,
                value,
            } => set_value(&text, section, key, value),
            Edit::Remove { section, key } => remove_value(&text, section, key),
        };
    }
    let settings = match parse(&text) {
        Ok(s) if ok(&s) => s,
        _ => return Err(WriteError::WouldNotRead),
    };

    // The process and a count in the name: two writers never share a temporary file, even
    // two threads of one program when the lock was not had.
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let mut tmp_name = path.file_name().unwrap_or_default().to_owned();
    tmp_name.push(format!(
        ".{}-{}.tmp",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = path.with_file_name(tmp_name);
    let result = write_flushed(&tmp, &text).and_then(|()| rename_over(&tmp, path));
    match result {
        Ok(()) => Ok(settings),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(WriteError::Io(e))
        }
    }
}

/// Writes `text` to a new file at `path` and flushes it to the disk before returning, so the
/// rename that follows never puts an empty or half-written file in place after a power cut.
fn write_flushed(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

/// Renames `from` over `to`; a refusal (another program holds `to` open) is tried again.
fn rename_over(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(_) if tries < RENAME_RETRIES => {
                tries += 1;
                std::thread::sleep(RENAME_PAUSE);
            }
            other => return other,
        }
    }
}

/// Every key of the settings file, by section.
const KEYS: &[(&str, &[&str])] = &[
    (
        "general",
        &["start_at_sign_in", "tray_icon", "first_run_done"],
    ),
    (
        "shortcuts",
        &[
            "screenshot",
            "record",
            "text_extractor",
            "take_screenshot_key",
            "take_record_key",
            "take_print_screen",
            "print_screen_full_screen",
            "take_text_key",
            "always_win_shift_s",
            "extra_screenshot",
            "extra_record",
        ],
    ),
    (
        "screenshots",
        &[
            "quick_markup",
            "mode",
            "auto_save",
            "folder",
            "format",
            "preview_seconds",
            "preview",
            "preview_errors",
            "notification",
            "sound",
            "copied_toast",
            "auto_copy_edits",
            "picker_copy_on_click",
            "picker_copy_format",
            "selection_magnifier",
            "magnifier_slow_pointer",
            "magnifier_hint_shown",
            "start_tool",
            "last_tool",
        ],
    ),
    (
        "recording",
        &[
            "enabled",
            "fps",
            "system_sound",
            "microphone",
            "pointer",
            "countdown",
            "auto_save",
            "folder",
            "after_stop",
        ],
    ),
    (
        "text",
        &[
            "enabled",
            "extractor_auto_copy",
            "extractor_remove_line_breaks",
        ],
    ),
];

/// The keys whose values differ between `old` and `new`, as edits: a key that is set in
/// `new` is a `Set`, an optional key that is none in `new` but not in `old` a `Remove`.
pub fn edits_between(old: &Settings, new: &Settings) -> Vec<Edit> {
    let (Ok(old), Ok(new)) = (toml::Table::try_from(old), toml::Table::try_from(new)) else {
        return Vec::new();
    };
    let value_of = |table: &toml::Table, section: &str, key: &str| {
        table
            .get(section)
            .and_then(toml::Value::as_table)
            .and_then(|t| t.get(key))
            .cloned()
    };
    let mut edits = Vec::new();
    for &(section, keys) in KEYS {
        for &key in keys {
            let was = value_of(&old, section, key);
            let now = value_of(&new, section, key);
            if was == now {
                continue;
            }
            edits.push(match now {
                Some(value) => Edit::Set {
                    section,
                    key,
                    value: value.to_string(),
                },
                None => Edit::Remove { section, key },
            });
        }
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModeName;
    use std::path::PathBuf;

    /// A fresh folder of this test's own beside the test program, under cargo's target
    /// folder (never C:'s temp, never the real settings folder).
    fn scratch(tag: &str) -> PathBuf {
        let exe = std::env::current_exe().expect("test program path");
        let dir = exe
            .parent()
            .expect("test program folder")
            .join(format!("snip-settings-write-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch folder");
        dir
    }

    fn set(section: &'static str, key: &'static str, value: &str) -> Edit {
        Edit::Set {
            section,
            key,
            value: value.to_owned(),
        }
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read folder")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn only_the_edited_lines_change() {
        let dir = scratch("lines");
        let file = dir.join("settings.toml");
        let before = "# my notes\r\n[general]\r\ntray_icon = true\r\nmy_own = 7\r\n\r\n[screenshots]\r\n# the mode\r\nmode = \"rectangle\"\r\nsound = false\r\n";
        std::fs::write(&file, before).expect("seed");
        let got = write_values(&file, &[set("screenshots", "mode", "\"window\"")], |s| {
            s.screenshots.mode == ModeName::Window
        })
        .expect("written");
        assert_eq!(got.screenshots.mode, ModeName::Window);
        let after = std::fs::read_to_string(&file).expect("read back");
        assert_eq!(after, before.replace("\"rectangle\"", "\"window\""));
    }

    #[test]
    fn an_unreadable_file_is_never_replaced() {
        let dir = scratch("unreadable");
        let file = dir.join("settings.toml");
        // Not UTF-8: it exists but cannot be read as text.
        std::fs::write(&file, [0xff, 0xfe, 0x00, 0x9f]).expect("seed");
        let r = write_values(&file, &[set("screenshots", "mode", "\"window\"")], |_| true);
        assert!(matches!(r, Err(WriteError::Unreadable(_))));
        assert_eq!(
            std::fs::read(&file).expect("read"),
            [0xff, 0xfe, 0x00, 0x9f]
        );
        // A missing file counts as empty and is created.
        let fresh = dir.join("new.toml");
        write_values(&fresh, &[set("general", "tray_icon", "true")], |s| {
            s.general.tray_icon
        })
        .expect("created");
        assert_eq!(
            std::fs::read_to_string(&fresh).expect("read"),
            "[general]\ntray_icon = true\n"
        );
    }

    #[test]
    fn a_result_that_does_not_read_back_is_not_written() {
        let dir = scratch("noread");
        let file = dir.join("settings.toml");
        let before = "[recording]\nfps = 30\n";
        std::fs::write(&file, before).expect("seed");
        let r = write_values(&file, &[set("recording", "fps", "24")], |_| true);
        assert!(matches!(r, Err(WriteError::WouldNotRead)));
        assert_eq!(std::fs::read_to_string(&file).expect("read"), before);
        // `ok` refusing counts the same.
        let r = write_values(&file, &[set("recording", "fps", "60")], |_| false);
        assert!(matches!(r, Err(WriteError::WouldNotRead)));
        assert_eq!(std::fs::read_to_string(&file).expect("read"), before);
    }

    /// Two writers at the same time (Core and `snip-ui`, here two threads) lose none of
    /// each other's keys: the read-edit-rename runs under the settings lock.
    #[test]
    fn writers_at_the_same_time_keep_each_others_keys() {
        let dir = scratch("race");
        let file = dir.join("settings.toml");
        std::fs::write(&file, "[general]\ntray_icon = true\n").expect("seed");
        let keys = |who: &str| -> Vec<&'static str> {
            (0..40)
                .map(|i| &*Box::leak(format!("{who}{i}").into_boxed_str()))
                .collect()
        };
        let (a, b) = (keys("a"), keys("b"));
        std::thread::scope(|scope| {
            for keys in [&a, &b] {
                let file = &file;
                scope.spawn(move || {
                    for &key in keys {
                        write_values(file, &[set("general", key, "1")], |_| true)
                            .expect("write works");
                    }
                });
            }
        });
        let text = std::fs::read_to_string(&file).expect("read");
        for key in a.iter().chain(&b) {
            assert!(
                text.lines().any(|l| l == format!("{key} = 1")),
                "{key} lost"
            );
        }
        assert_eq!(files(&dir), ["settings.toml"]);
    }

    #[test]
    fn atomic_write_never_leaves_a_partial_file() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = scratch("atomic");
        let file = dir.join("settings.toml");
        std::fs::write(&file, "[screenshots]\nmode = \"rectangle\"\n").expect("seed");
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let mut reads = 0u32;
                while !done.load(Ordering::Acquire) {
                    // A read that fails while the rename is under way is fine; a read that
                    // succeeds must never be half a file.
                    if let Ok(text) = std::fs::read_to_string(&file) {
                        let r = parse(&text);
                        assert!(
                            !matches!(r, Err(crate::SettingsError::Syntax { .. })),
                            "partial file: {text:?}"
                        );
                        reads += 1;
                    }
                }
                reads
            });
            for i in 0..200 {
                let mode = if i % 2 == 0 {
                    "\"window\""
                } else {
                    "\"freeform\""
                };
                write_values(&file, &[set("screenshots", "mode", mode)], |_| true)
                    .expect("write works");
            }
            done.store(true, Ordering::Release);
            assert!(reader.join().expect("reader ran") > 0);
        });
    }

    /// `KEYS` must name every key the schema writes, or `edits_between` would miss one.
    #[test]
    fn the_key_list_covers_the_schema() {
        let mut all = Settings::default();
        let key: crate::Shortcut = "Ctrl+F1".parse().expect("a shortcut");
        all.shortcuts.extra_screenshot = Some(key);
        all.shortcuts.extra_record = Some(key);
        let table = toml::Table::try_from(&all).expect("table");
        assert_eq!(table.len(), KEYS.len());
        for (section, keys) in &table {
            let listed = KEYS
                .iter()
                .find(|(s, _)| s == section)
                .expect("section listed")
                .1;
            let inner = keys.as_table().expect("section table");
            for k in inner.keys() {
                assert!(listed.contains(&k.as_str()), "{section}.{k} not listed");
            }
            assert_eq!(inner.len(), listed.len(), "{section}");
        }
    }
}
