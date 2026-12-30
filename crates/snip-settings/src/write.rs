//! The one writer of the settings file, shared by Core and `snip-ui`.
//!
//! Each writer reads the file just before it writes, changes only its own keys line by
//! line, and writes the result to a temporary file in the same folder that it then renames
//! over the settings file, so a reader never sees half a file. The read-edit-rename runs
//! under a lock the two programs share (`crate::lock`), so neither renames a stale copy over
//! the other's keys. If both programs write the same key, the last write wins.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use toml::de::DeTable;
use toml::{Table, Value};

use crate::schema::read;
use crate::{Settings, remove_value, set_value};

/// How often a write is tried in all, 20 ms apart, each time on the file as it then is:
/// another program may hold it for a moment, or be writing it.
const TRIES: u32 = 6;
const PAUSE: Duration = Duration::from_millis(20);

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

/// A setting's section and key.
pub(crate) type Key = (&'static str, &'static str);

impl Edit {
    pub(crate) fn key(&self) -> Key {
        match self {
            Edit::Set { section, key, .. } | Edit::Remove { section, key } => (section, key),
        }
    }

    /// The new value, or None for a removal or invalid TOML.
    pub(crate) fn parsed_value(&self) -> Option<Value> {
        match self {
            Edit::Set { value, .. } => format!("v = {value}").parse::<Table>().ok()?.remove("v"),
            Edit::Remove { .. } => None,
        }
    }

    /// Whether the value written is good, `wrong` naming the file's wrong ones
    /// ([`crate::Reading::wrong`]).
    fn reads_back(&self, wrong: &[String]) -> bool {
        !wrong
            .iter()
            .any(|w| w == self.key().0 || w.split_once('.') == Some(self.key()))
    }
}

/// Why the settings file was not written.
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    /// The file exists but cannot be read (locked, not UTF-8); it is never replaced.
    #[error("the settings file exists but cannot be read: {0}")]
    Unreadable(std::io::Error),
    /// The file is no TOML, so nobody can tell what an edit would change; it stays as it is.
    #[error("the settings file is not valid TOML")]
    Broken,
    /// Another program kept writing the file, or gave the key another value; its text stays.
    #[error("the settings file keeps being changed by another program")]
    Changed,
    /// The edited text would not read back (or `ok` refused it), or the one value could not
    /// be changed without anything else; nothing was written.
    #[error("the settings file would not read back after the change")]
    WouldNotRead,
    /// The temporary file could not be written or renamed over the settings file.
    #[error("cannot write the settings file: {0}")]
    Io(std::io::Error),
}

/// Applies `edits` to the settings file at `path` and writes it atomically. The file is
/// read just before writing (a missing file counts as empty), every other line, comment and
/// unknown key stays, and the result must parse and satisfy `ok`, else nothing is written.
/// A program that writes the file without the lock (an editor, a test harness) while the
/// copy is flushed keeps its write: the file is read again before the rename, and one that
/// changed is not replaced. A write that fails is tried [`TRIES`] times on what the file
/// then says, unless one of the keys got another value there meanwhile or, when it could not
/// be read at first, somebody wrote it since; it is over when this returns. Returns the
/// settings as written.
pub fn write_values(
    path: &Path,
    edits: &[Edit],
    ok: impl Fn(&Settings) -> bool,
) -> Result<Settings, WriteError> {
    write_values_with(path, edits, ok, &mut None, || ())
}

/// [`write_values`], calling `between` each time before the file is read again: with the
/// temporary copy on disk, and before another try (where a test writes it from outside). `said` gets what the
/// edited keys said when the file could first be read, unless it is given.
pub(crate) fn write_values_with(
    path: &Path,
    edits: &[Edit],
    ok: impl Fn(&Settings) -> bool,
    said: &mut Option<Vec<Option<Value>>>,
    mut between: impl FnMut(),
) -> Result<Settings, WriteError> {
    let _lock = crate::lock::take(path);
    let began = modified(path);
    let mut tries = 1;
    loop {
        match write_once(path, edits, &ok, began, said, &mut between) {
            Err(e) if tries < TRIES && !matches!(e, WriteError::WouldNotRead) => {
                tries += 1;
                between();
                std::thread::sleep(PAUSE);
            }
            done => return done,
        }
    }
}

fn write_once(
    path: &Path,
    edits: &[Edit],
    ok: &impl Fn(&Settings) -> bool,
    began: Option<SystemTime>,
    said: &mut Option<Vec<Option<Value>>>,
    between: &mut impl FnMut(),
) -> Result<Settings, WriteError> {
    let before = read_text(path)?;
    let table = table_of(&before.0).ok_or(WriteError::Broken)?;
    // Nobody knows what the keys said before somebody wrote it.
    if said.is_none() && modified(path) != began {
        return Err(WriteError::Changed);
    }
    // A `nan`, which equals nothing, counts as none.
    let says = |edit: &Edit| {
        let value = table.get(edit.key().0)?.get(edit.key().1)?;
        Some(value.clone()).filter(|v| v == value)
    };
    let says: Vec<Option<Value>> = edits.iter().map(says).collect();
    let newer = match said {
        Some(first) => *first != says,
        None => {
            *said = Some(says);
            false
        }
    };
    let (text, settings) = edited(&before.0, table, edits, ok)?;
    // Skip temp-file creation, fsync, and atomic rename when the file already exists on disk
    // with identical bytes.
    if before.1 && text == before.0 {
        return Ok(settings);
    }
    // A newer value than at the first try is not replaced.
    if newer {
        return Err(WriteError::Changed);
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(WriteError::Io)?;
    }
    let tmp = Temporary::beside(path, &text).map_err(WriteError::Io)?;
    between();
    // The fsync can take hundreds of milliseconds on a busy disk, long enough for a whole
    // write by a program that does not take the lock to land in between.
    if read_text(path)? != before {
        return Err(WriteError::Changed);
    }
    tmp.replace(path).map_err(WriteError::Io)?;
    Ok(settings)
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// The settings file's text, and whether it exists (a missing file reads as empty).
fn read_text(path: &Path) -> Result<(String, bool), WriteError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok((text, true)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok((String::new(), false)),
        Err(e) => Err(WriteError::Unreadable(e)),
    }
}

/// `original` with `edits` made, and the settings it reads back as; an error when an
/// edit cannot be made alone, the result does not read back or `ok` refuses it. A wrong value
/// elsewhere in the file stays as it is and holds nothing back.
fn edited(
    original: &str,
    mut table: Table,
    edits: &[Edit],
    ok: &impl Fn(&Settings) -> bool,
) -> Result<(String, Settings), WriteError> {
    let mut text = original.to_owned();
    for edit in edits {
        // The check of each edit already parsed the next edit's input.
        (text, table) = with_edit(&text, table, edit).ok_or(WriteError::WouldNotRead)?;
    }
    drop(table);
    match read(&text) {
        Ok(r) if edits.iter().all(|e| e.reads_back(&r.wrong)) && ok(&r.settings) => {
            Ok((text, r.settings))
        }
        _ => Err(WriteError::WouldNotRead),
    }
}

/// `text` with `edit` made. The line edit does for a file laid out as Facet writes it. One
/// written by hand may give a section another way (`recording.fps = 60`,
/// `recording = { fps = 60 }`): when the line edit changes anything but the
/// one value, or not that, the edit is made where the parser found the section. `None` when
/// neither changes exactly that value: nothing is guessed.
fn with_edit(text: &str, table: Table, edit: &Edit) -> Option<(String, Table)> {
    let lines = match edit {
        Edit::Set {
            section,
            key,
            value,
        } => set_value(text, section, key, value),
        Edit::Remove { section, key } => remove_value(text, section, key),
    };
    let wanted = wanted(table, edit)?;
    let checked = |text: String| {
        let table = table_of(&text)?;
        same_table(&table, &wanted).then_some((text, table))
    };
    checked(lines).or_else(|| checked(in_place(text, edit)?))
}

/// Whether two tables say the same, a `nan` being the same as another.
fn same_table(a: &Table, b: &Table) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(key, v)| b.get(key).is_some_and(|w| same_value(v, w)))
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Table(a), Value::Table(b)) => same_table(a, b),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(v, w)| same_value(v, w))
        }
        (Value::Float(a), Value::Float(b)) => a == b || (a.is_nan() && b.is_nan()),
        _ => a == b,
    }
}

/// What `text` says, an empty section counting as none.
fn table_of(text: &str) -> Option<Table> {
    let mut table: Table = text.parse().ok()?;
    table.retain(|_, v| !v.as_table().is_some_and(Table::is_empty));
    Some(table)
}

/// What the file should say after this edit changes just its own value.
fn wanted(mut table: Table, edit: &Edit) -> Option<Table> {
    match edit {
        Edit::Set { section, key, .. } => {
            let value = edit.parsed_value()?;
            table
                .entry(*section)
                .or_insert_with(|| Table::new().into())
                .as_table_mut()?
                .insert((*key).to_owned(), value);
        }
        Edit::Remove { section, key } => {
            if let Some(s) = table.get_mut(*section).and_then(|s| s.as_table_mut()) {
                s.remove(*key);
                if s.is_empty() {
                    table.remove(*section);
                }
            }
        }
    }
    Some(table)
}

/// `edit` made in `text` at the places the parser gives, for a section that is there; the
/// rest of the text, comments too, stays as it was.
fn in_place(text: &str, edit: &Edit) -> Option<String> {
    let (Edit::Set { section, key, .. } | Edit::Remove { section, key }) = edit;
    let document = DeTable::parse(text).ok()?;
    let (name, table) = document
        .get_ref()
        .iter()
        .find(|(k, _)| k.get_ref() == section)?;
    let entries = table.get_ref().as_table()?;
    let found = entries
        .iter()
        .find(|(k, _)| k.get_ref() == key)
        .map(|(k, v)| (k.span(), v.span()));
    let inline = text.get(table.span())?.starts_with('{');
    // The first line begins after a byte order mark, which has to stay first in the file.
    let first = text.len() - text.trim_start_matches('\u{FEFF}').len();
    let line_start = |at: usize| Some(text.get(..at)?.rfind('\n').map_or(first, |n| n + 1));
    let line_end = |at: usize| {
        Some(
            text.get(at..)?
                .find('\n')
                .map_or(text.len(), |n| at + n + 1),
        )
    };
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };

    let (place, new) = match (edit, found) {
        (Edit::Set { value, .. }, Some((_, old))) => (old, value.clone()),
        (Edit::Set { value, .. }, None) if inline => {
            let first = table.span().start + 1;
            let comma = if entries.is_empty() { " " } else { "," };
            (first..first, format!(" {key} = {value}{comma}"))
        }
        (Edit::Set { value, .. }, None) => {
            // Above the first of the section's dotted keys.
            let start = line_start(name.span().start)?;
            (start..start, format!("{section}.{key} = {value}{newline}"))
        }
        (Edit::Remove { .. }, None) => return Some(text.to_owned()),
        (Edit::Remove { .. }, Some((k, v))) if inline => {
            // With the comma after it, or the one before the last.
            let after = text.get(v.end..)?.trim_start();
            let place = match after.strip_prefix(',') {
                Some(rest) => k.start..text.len() - rest.trim_start().len(),
                None => {
                    let before = text.get(..k.start)?;
                    let kept = before.trim_end().strip_suffix(',').unwrap_or(before);
                    kept.len()..v.end
                }
            };
            (place, String::new())
        }
        (Edit::Remove { .. }, Some((k, v))) => {
            (line_start(k.start)?..line_end(v.end)?, String::new())
        }
    };
    let mut out = text.to_owned();
    out.replace_range(place, &new);
    Some(out)
}

/// The new text in a file of this attempt's own beside the settings file, removed when
/// dropped unless it took that file's place.
struct Temporary {
    path: PathBuf,
    moved: bool,
}

impl Temporary {
    /// Writes `text` to a new file beside `path` and flushes it to the disk before
    /// returning, so the rename that follows never puts an empty or half-written file in
    /// place after a power cut. A name that is taken, by whatever it may be, is left alone.
    fn beside(path: &Path, text: &str) -> std::io::Result<Temporary> {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let (mut file, tmp) = loop {
            let mut name = path.file_name().unwrap_or_default().to_owned();
            let n = COUNT.fetch_add(1, Ordering::Relaxed);
            name.push(format!(".{}-{n}.tmp", std::process::id()));
            let tmp = path.with_file_name(name);
            match std::fs::File::create_new(&tmp) {
                Ok(file) => {
                    let moved = false;
                    break (file, Temporary { path: tmp, moved });
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        };
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        Ok(tmp)
    }

    fn replace(mut self, path: &Path) -> std::io::Result<()> {
        std::fs::rename(&self.path, path)?;
        self.moved = true;
        Ok(())
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.moved {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn toml_bool(v: &bool) -> String {
    if *v { "true" } else { "false" }.to_owned()
}

fn toml_u8(v: &u8) -> String {
    v.to_string()
}

fn toml_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    out.push_str(s);
    out.push('"');
    out
}

fn toml_string(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

fn toml_shortcut(s: &crate::Shortcut) -> String {
    format!("\"{s}\"")
}

macro_rules! diff_fields {
    ($edits:expr, $section:literal, $old:expr, $new:expr; $($field:ident => $fmt:expr),* $(,)?) => {
        $(
            if $old.$field != $new.$field {
                $edits.push(Edit::Set {
                    section: $section,
                    key: stringify!($field),
                    value: ($fmt)(&$new.$field),
                });
            }
        )*
    };
}

macro_rules! diff_opt_shortcuts {
    ($edits:expr, $section:literal, $old:expr, $new:expr; $($field:ident),* $(,)?) => {
        $(
            if $old.$field != $new.$field {
                $edits.push(match $new.$field {
                    Some(v) => Edit::Set {
                        section: $section,
                        key: stringify!($field),
                        value: toml_shortcut(&v),
                    },
                    None => Edit::Remove {
                        section: $section,
                        key: stringify!($field),
                    },
                });
            }
        )*
    };
}

/// The keys whose values differ between `old` and `new`, as edits: a key that is set in
/// `new` is a `Set`, an optional key that is none in `new` but not in `old` a `Remove`.
pub fn edits_between(old: &Settings, new: &Settings) -> Vec<Edit> {
    let mut edits = Vec::new();
    diff_fields!(edits, "general", old.general, new.general;
        start_at_sign_in => toml_bool,
        tray_icon => toml_bool,
        open_with => toml_bool,
        first_run_done => toml_bool,
        paused => toml_bool,
        online => |v: &crate::Online| toml_quoted(v.as_str()),
        update_not_now => toml_string,
    );
    diff_fields!(edits, "shortcuts", old.shortcuts, new.shortcuts;
        screenshot => toml_shortcut,
        record => toml_shortcut,
        text_extractor => toml_shortcut,
        color_picker => toml_shortcut,
        take_screenshot_key => toml_bool,
        take_record_key => toml_bool,
        take_print_screen => toml_bool,
        print_screen_full_screen => toml_bool,
        take_window_key => toml_bool,
        take_text_key => toml_bool,
        take_picker_key => toml_bool,
        take_pin_clipboard_key => toml_bool,
        always_win_shift_s => toml_bool,
    );
    diff_opt_shortcuts!(edits, "shortcuts", old.shortcuts, new.shortcuts;
        extra_screenshot,
        extra_record,
        pin_clipboard,
    );
    diff_fields!(edits, "screenshots", old.screenshots, new.screenshots;
        mode => |v: &crate::ModeName| toml_quoted(v.as_str()),
    );
    diff_fields!(edits, "screenshots", old.screenshots, new.screenshots;
        quick_markup => toml_bool,
        pointer => toml_bool,
        auto_save => toml_bool,
        folder => toml_string,
        format => |v: &crate::ImageFormat| toml_quoted(v.as_str()),
        preview_seconds => toml_u8,
        preview => toml_bool,
        preview_errors => toml_bool,
        notification => |v: &crate::Notification| toml_quoted(v.as_str()),
        sound => toml_bool,
        copied_toast => toml_bool,
        auto_copy_edits => toml_bool,
        picker_copy_on_click => toml_bool,
        picker_copy_format => |v: &crate::PickerCopyFormat| toml_quoted(v.as_str()),
        selection_magnifier => |v: &crate::MagnifierMode| toml_quoted(v.as_str()),
        magnifier_slow_pointer => toml_bool,
        magnifier_hint_shown => toml_u8,
        start_tool => |v: &crate::StartTool| toml_quoted(v.as_str()),
        last_tool => |v: &crate::ToolName| toml_quoted(v.as_str()),
        unified_overlay => toml_bool,
        magnetic_edges => toml_bool,
        rectangle_zones => |v: &crate::RectangleZones| toml_quoted(v.as_str()),
        zones_light => |v: &crate::ZonesLight| toml_quoted(v.as_str()),
        zones_hint_shown => toml_u8,
        pin_hint_shown => toml_u8,
        pins => toml_bool,
    );
    diff_fields!(edits, "recording", old.recording, new.recording;
        enabled => toml_bool,
        fps => toml_u8,
        system_sound => toml_bool,
        microphone => toml_bool,
        pointer => toml_bool,
        countdown => toml_bool,
        auto_save => toml_bool,
        folder => toml_string,
        after_stop => |v: &crate::AfterStop| toml_quoted(v.as_str()),
        game_mode => toml_bool,
        game_hud => |v: &crate::GameHudMode| toml_quoted(v.as_str()),
        game_sound_cue => toml_bool,
        game_always_save => toml_bool,
    );
    diff_fields!(edits, "text", old.text, new.text;
        enabled => toml_bool,
        extractor_auto_copy => toml_bool,
        extractor_remove_line_breaks => toml_bool,
        pen_hides_words => toml_bool,
    );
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
    fn each_edit_of_a_batch_sees_the_last_checked_file() {
        let dir = scratch("checked-batch");
        let file = dir.join("settings.toml");
        let first = "# keep\r\nshortcuts = { extra_record = \"Ctrl+F7\", own = 1 }\r\n";
        let last = "[other]\r\nunknown = [nan, 1, 2]\r\n";
        std::fs::write(&file, format!("{first}{last}")).unwrap();
        let edits = [
            Edit::Remove {
                section: "shortcuts",
                key: "extra_record",
            },
            set("shortcuts", "take_text_key", "false"),
            set("shortcuts", "take_text_key", "true"),
        ];
        write_values(&file, &edits, |_| true).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            saved,
            format!("# keep\r\nshortcuts = {{ take_text_key = true, own = 1 }}\r\n{last}")
        );
        // A bad final choice leaves even the successful earlier edit out.
        let invalid = [
            set("shortcuts", "take_text_key", "false"),
            set("shortcuts", "take_text_key", "99"),
        ];
        assert!(matches!(
            write_values(&file, &invalid, |_| true),
            Err(WriteError::WouldNotRead)
        ));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
        assert_eq!(files(&dir), ["settings.toml"]);
        std::fs::remove_dir_all(dir).unwrap();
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

    /// A wrong value the user left in the file keeps nothing else from being written, and
    /// stays as they wrote it.
    #[test]
    fn a_wrong_value_elsewhere_holds_no_write_back() {
        let dir = scratch("wrong-elsewhere");
        let file = dir.join("settings.toml");
        std::fs::write(&file, "[recording]\nfps = 50 # mine\n").expect("seed");
        let got = write_values(&file, &[set("general", "paused", "true")], |s| {
            s.general.paused
        })
        .expect("written");
        assert!(got.general.paused);
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "[recording]\nfps = 50 # mine\n\n[general]\npaused = true\n"
        );
    }

    /// A section the user wrote with dotted keys, as an inline table or under a quoted name
    /// takes a changed, a new and a removed value; comments, keys Facet doesn't know and the
    /// line endings stay.
    #[test]
    fn a_file_written_by_hand_in_another_style_takes_each_edit() {
        let edits = [
            set("shortcuts", "record", "\"Ctrl+F9\""),
            set("shortcuts", "take_text_key", "false"),
            Edit::Remove {
                section: "shortcuts",
                key: "extra_record",
            },
        ];
        // Before, then the text after each edit made on it alone.
        let cases = [
            (
                "# mine\r\nshortcuts.record = \"Ctrl+F8\" # r\r\nshortcuts.extra_record = \"Ctrl+F7\"\r\nshortcuts.own = 1\r\n",
                [
                    "# mine\r\nshortcuts.record = \"Ctrl+F9\" # r\r\nshortcuts.extra_record = \"Ctrl+F7\"\r\nshortcuts.own = 1\r\n",
                    "# mine\r\nshortcuts.take_text_key = false\r\nshortcuts.record = \"Ctrl+F8\" # r\r\nshortcuts.extra_record = \"Ctrl+F7\"\r\nshortcuts.own = 1\r\n",
                    "# mine\r\nshortcuts.record = \"Ctrl+F8\" # r\r\nshortcuts.own = 1\r\n",
                ],
            ),
            (
                "shortcuts = { record = \"Ctrl+F8\", own = 1, extra_record = \"Ctrl+F7\" } # mine\n[text]\nenabled = false\n",
                [
                    "shortcuts = { record = \"Ctrl+F9\", own = 1, extra_record = \"Ctrl+F7\" } # mine\n[text]\nenabled = false\n",
                    "shortcuts = { take_text_key = false, record = \"Ctrl+F8\", own = 1, extra_record = \"Ctrl+F7\" } # mine\n[text]\nenabled = false\n",
                    "shortcuts = { record = \"Ctrl+F8\", own = 1 } # mine\n[text]\nenabled = false\n",
                ],
            ),
            (
                "\"shortcuts\" = { \"extra_record\" = \"Ctrl+F7\", 'record' = \"Ctrl+F8\" }\n",
                [
                    "\"shortcuts\" = { \"extra_record\" = \"Ctrl+F7\", 'record' = \"Ctrl+F9\" }\n",
                    "\"shortcuts\" = { take_text_key = false, \"extra_record\" = \"Ctrl+F7\", 'record' = \"Ctrl+F8\" }\n",
                    "\"shortcuts\" = { 'record' = \"Ctrl+F8\" }\n",
                ],
            ),
            (
                "[\"shortcuts\"] # mine\nrecord = \"Ctrl+F8\"\n\"extra_record\" = \"Ctrl+F7\"\n",
                [
                    "[\"shortcuts\"] # mine\nrecord = \"Ctrl+F9\"\n\"extra_record\" = \"Ctrl+F7\"\n",
                    "[\"shortcuts\"] # mine\nrecord = \"Ctrl+F8\"\n\"extra_record\" = \"Ctrl+F7\"\ntake_text_key = false\n",
                    "[\"shortcuts\"] # mine\nrecord = \"Ctrl+F8\"\n",
                ],
            ),
            // A byte order mark stays the first thing in the file.
            (
                "\u{FEFF}shortcuts.extra_record = \"Ctrl+F7\"\nshortcuts.record = \"Ctrl+F8\"\n",
                [
                    "\u{FEFF}shortcuts.extra_record = \"Ctrl+F7\"\nshortcuts.record = \"Ctrl+F9\"\n",
                    "\u{FEFF}shortcuts.take_text_key = false\nshortcuts.extra_record = \"Ctrl+F7\"\nshortcuts.record = \"Ctrl+F8\"\n",
                    "\u{FEFF}shortcuts.record = \"Ctrl+F8\"\n",
                ],
            ),
        ];
        let dir = scratch("by-hand");
        let file = dir.join("settings.toml");
        for (before, after) in cases {
            for (edit, want) in edits.iter().zip(after) {
                std::fs::write(&file, before).expect("seed");
                let got = write_values(&file, std::slice::from_ref(edit), |_| true);
                assert!(got.is_ok(), "{edit:?} on {before:?}: {got:?}");
                let text = std::fs::read_to_string(&file).expect("read back");
                assert_eq!(text, want, "{edit:?} on {before:?}");
            }
        }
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

    /// A whole-file write by a program without the lock (an editor, the e2e harness) that
    /// lands while the copy is flushed is kept, with the edit made on it: the rename used to
    /// put the copy read before it back over it, and Core then saw no change.
    #[test]
    fn an_outside_write_during_the_flush_is_kept() {
        let dir = scratch("outside");
        let file = dir.join("settings.toml");
        std::fs::write(&file, "[screenshots]\nmode = \"rectangle\"\n").expect("seed");
        let outside = "[screenshots]\nmode = \"window\"\nquick_markup = false\n";
        let mut once = Some(());
        let got = write_values_with(
            &file,
            &[set("screenshots", "last_tool", "\"pen\"")],
            |_| true,
            &mut None,
            || {
                if once.take().is_some() {
                    std::fs::write(&file, outside).expect("outside write");
                }
            },
        )
        .expect("written");
        let after = std::fs::read_to_string(&file).expect("read back");
        assert_eq!(after, format!("{outside}last_tool = \"pen\"\n"));
        assert_eq!(got.screenshots.mode, ModeName::Window);
        assert_eq!(files(&dir), ["settings.toml"], "no temporary file left");
    }

    /// A key that another program gives a value of its own during the call keeps it: the
    /// older choice is refused.
    #[test]
    fn a_key_changed_during_the_call_keeps_the_newer_value() {
        let dir = scratch("overtaken");
        let file = dir.join("settings.toml");
        let outside = "[recording]\nmicrophone = false\n";
        for before in ["[recording]\n", "[recording]\nmicrophone = true\n"] {
            std::fs::write(&file, before).expect("seed");
            let edits = [
                set("recording", "microphone", "true"),
                set("recording", "fps", "30"),
            ];
            let mut once = Some(());
            let r = write_values_with(
                &file,
                &edits,
                |_| true,
                &mut None,
                || {
                    if once.take().is_some() {
                        std::fs::write(&file, outside).expect("outside write");
                    }
                },
            );
            let after = std::fs::read_to_string(&file).expect("read back");
            assert_eq!(after, outside, "{r:?}");
            assert!(matches!(r, Err(WriteError::Changed)));
        }
    }

    /// A value that equals nothing, not even itself, is replaced like any other.
    #[test]
    fn a_nan_does_not_look_like_a_newer_value() {
        let file = scratch("nan").join("settings.toml");
        std::fs::write(&file, "[recording]\nfps = nan\n").expect("seed");
        write_values(&file, &[set("recording", "fps", "30")], |_| true).expect("written");
        let after = std::fs::read_to_string(&file).expect("read back");
        assert_eq!(after, "[recording]\nfps = 30\n");
    }

    /// A file that cannot be read as the call begins and is written meanwhile is somebody's
    /// newer version: the choice is refused. One that only gets free is written.
    #[test]
    fn a_file_repaired_during_the_call_keeps_its_value() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("repaired");
        let file = dir.join("settings.toml");
        let before = "[recording]\nmicrophone = true\n";
        let repaired = "[recording]\nmicrophone = false # later\n";
        for (locked, written) in [(false, true), (true, true), (true, false)] {
            std::fs::write(&file, if locked { before } else { "[recording" }).expect("seed");
            // Written a while ago, whatever the clock's steps.
            let old = SystemTime::now() - Duration::from_secs(60);
            let seed = std::fs::File::options().write(true).open(&file);
            seed.and_then(|f| f.set_modified(old)).expect("older");
            let mut held = locked.then(|| {
                let alone = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(&file);
                alone.expect("held")
            });
            let mut once = Some(());
            let r = write_values_with(
                &file,
                &[
                    set("recording", "microphone", "true"),
                    set("recording", "fps", "30"),
                ],
                |_| true,
                &mut None,
                || {
                    drop(held.take());
                    if once.take().is_some() && written {
                        std::fs::write(&file, repaired).expect("outside write");
                    }
                },
            );
            let after = std::fs::read_to_string(&file).expect("read back");
            if written {
                assert_eq!(after, repaired, "{r:?}");
                assert!(matches!(r, Err(WriteError::Changed)));
            } else {
                assert_eq!(after, format!("{before}fps = 30\n"), "{r:?}");
            }
        }
    }

    /// A file that is no TOML, and one whose only `[general]` stands inside a note, are
    /// refused and stay byte for byte: an edit never repairs or rewrites what isn't its own.
    #[test]
    fn a_file_the_edit_cannot_be_checked_in_stays_as_it_is() {
        let dir = scratch("unchecked");
        let file = dir.join("settings.toml");
        for before in [
            "[general]\npaused = \n[screenshots]\nauto_save = false\n",
            "note = '''\n[general]\npaused = true\n'''\n[screenshots]\nauto_save = false\n",
        ] {
            std::fs::write(&file, before).expect("seed");
            let r = write_values(&file, &[set("general", "paused", "false")], |s| {
                !s.general.paused
            });
            let after = std::fs::read_to_string(&file).expect("read back");
            assert_eq!(after, before, "{r:?}");
            assert!(r.is_err());
        }
    }

    /// A file that another program keeps changing, or leaves unreadable, while the copy is
    /// flushed is never renamed over; the writer's own temporary goes.
    #[test]
    fn a_file_changed_underneath_is_never_replaced() {
        let dir = scratch("underneath");
        let file = dir.join("settings.toml");
        let edit = [set("screenshots", "last_tool", "\"pen\"")];
        std::fs::write(&file, "[screenshots]\nquick_markup = false\n").expect("seed");
        let mut pass = 0;
        let r = write_values_with(
            &file,
            &edit,
            |_| true,
            &mut None,
            || {
                pass += 1;
                std::fs::write(&file, format!("own = {pass}\n")).expect("outside write");
            },
        );
        let after = std::fs::read_to_string(&file).expect("read back");
        assert_eq!(after, format!("own = {pass}\n"), "{r:?}");
        assert!(r.is_err());

        std::fs::write(&file, "").expect("seed");
        let half = [0xff, 0xfe, 0x00, 0x9f];
        let r = write_values_with(
            &file,
            &edit,
            |_| true,
            &mut None,
            || std::fs::write(&file, half).expect("outside write"),
        );
        assert_eq!(std::fs::read(&file).expect("read back"), half, "{r:?}");
        assert!(r.is_err());
        assert_eq!(files(&dir), ["settings.toml"], "no temporary file left");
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
                        let r = crate::parse(&text);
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

    #[test]
    fn creates_missing_parent_directory_only_when_write_is_valid() {
        let dir = scratch("missing-parent");
        let missing = dir.join("nested").join("Facet");
        let file = missing.join("settings.toml");
        // An invalid write does not create the missing directory.
        let r = write_values(&file, &[set("recording", "fps", "24")], |_| true);
        assert!(matches!(r, Err(WriteError::WouldNotRead)));
        assert!(!missing.exists());
        // A valid write creates it and writes the settings atomically.
        let got = write_values(&file, &[set("general", "tray_icon", "true")], |s| {
            s.general.tray_icon
        })
        .expect("created with parent");
        assert!(got.general.tray_icon);
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "[general]\ntray_icon = true\n"
        );
    }

    /// `edits_between` must cover every key in the schema and match TOML serialization
    /// byte for byte, including optional shortcut removal and escaped strings.
    #[test]
    fn edits_between_covers_every_key_and_matches_toml_table() {
        let old = Settings::default();
        let mut new = Settings::default();
        new.general.start_at_sign_in = !old.general.start_at_sign_in;
        new.general.tray_icon = !old.general.tray_icon;
        new.general.open_with = !old.general.open_with;
        new.general.first_run_done = !old.general.first_run_done;
        new.general.paused = !old.general.paused;
        new.general.online = crate::Online::On;
        new.general.update_not_now = "0.7.1".to_owned();
        let alt_key: crate::Shortcut = "Ctrl+Alt+F10".parse().expect("a shortcut");
        new.shortcuts.screenshot = alt_key;
        new.shortcuts.record = alt_key;
        new.shortcuts.text_extractor = alt_key;
        new.shortcuts.color_picker = alt_key;
        new.shortcuts.take_screenshot_key = !old.shortcuts.take_screenshot_key;
        new.shortcuts.take_record_key = !old.shortcuts.take_record_key;
        new.shortcuts.take_print_screen = !old.shortcuts.take_print_screen;
        new.shortcuts.print_screen_full_screen = !old.shortcuts.print_screen_full_screen;
        new.shortcuts.take_window_key = !old.shortcuts.take_window_key;
        new.shortcuts.take_text_key = !old.shortcuts.take_text_key;
        new.shortcuts.take_picker_key = !old.shortcuts.take_picker_key;
        new.shortcuts.take_pin_clipboard_key = !old.shortcuts.take_pin_clipboard_key;
        new.shortcuts.always_win_shift_s = !old.shortcuts.always_win_shift_s;
        new.shortcuts.extra_screenshot = Some(alt_key);
        new.shortcuts.extra_record = Some(alt_key);
        new.shortcuts.pin_clipboard = Some(alt_key);
        new.screenshots.quick_markup = !old.screenshots.quick_markup;
        new.screenshots.mode = ModeName::FullScreen;
        new.screenshots.pointer = !old.screenshots.pointer;
        new.screenshots.auto_save = !old.screenshots.auto_save;
        new.screenshots.folder = r#"D:\Snips\"Quoted""#.to_owned();
        new.screenshots.format = crate::ImageFormat::Jpg;
        new.screenshots.preview_seconds = 12;
        new.screenshots.preview = !old.screenshots.preview;
        new.screenshots.preview_errors = !old.screenshots.preview_errors;
        new.screenshots.notification = crate::Notification::Card;
        new.screenshots.sound = !old.screenshots.sound;
        new.screenshots.copied_toast = !old.screenshots.copied_toast;
        new.screenshots.auto_copy_edits = !old.screenshots.auto_copy_edits;
        new.screenshots.picker_copy_on_click = !old.screenshots.picker_copy_on_click;
        new.screenshots.picker_copy_format = crate::PickerCopyFormat::Rgb;
        new.screenshots.selection_magnifier = crate::MagnifierMode::Auto;
        new.screenshots.magnifier_slow_pointer = !old.screenshots.magnifier_slow_pointer;
        new.screenshots.magnifier_hint_shown = 3;
        new.screenshots.start_tool = crate::StartTool::Pen;
        new.screenshots.last_tool = crate::ToolName::Blur;
        new.screenshots.unified_overlay = !old.screenshots.unified_overlay;
        new.screenshots.magnetic_edges = !old.screenshots.magnetic_edges;
        new.screenshots.rectangle_zones = crate::RectangleZones::Off;
        new.screenshots.zones_light = crate::ZonesLight::Always;
        new.screenshots.zones_hint_shown = 3;
        new.screenshots.pin_hint_shown = 3;
        new.screenshots.pins = !old.screenshots.pins;
        new.recording.enabled = !old.recording.enabled;
        new.recording.fps = 30;
        new.recording.system_sound = !old.recording.system_sound;
        new.recording.microphone = !old.recording.microphone;
        new.recording.pointer = !old.recording.pointer;
        new.recording.countdown = !old.recording.countdown;
        new.recording.auto_save = !old.recording.auto_save;
        new.recording.folder = r"D:\Videos\Rec".to_owned();
        new.recording.after_stop = crate::AfterStop::Notify;
        new.recording.game_mode = !old.recording.game_mode;
        new.recording.game_hud = crate::GameHudMode::Toast;
        new.recording.game_sound_cue = !old.recording.game_sound_cue;
        new.recording.game_always_save = !old.recording.game_always_save;
        new.text.enabled = !old.text.enabled;
        new.text.extractor_auto_copy = !old.text.extractor_auto_copy;
        new.text.extractor_remove_line_breaks = !old.text.extractor_remove_line_breaks;
        new.text.pen_hides_words = !old.text.pen_hides_words;

        let table = toml::Table::try_from(&new).expect("table");
        let edits = edits_between(&old, &new);
        let total_keys: usize = table
            .values()
            .map(|v| v.as_table().expect("section table").len())
            .sum();
        assert_eq!(edits.len(), total_keys);
        for (section, keys) in &table {
            let inner = keys.as_table().expect("section table");
            for (key, value) in inner {
                let want_val = value.to_string();
                assert!(
                    edits.iter().any(|e| match e {
                        Edit::Set {
                            section: s,
                            key: k,
                            value: v,
                        } => *s == section && *k == key && *v == want_val,
                        Edit::Remove { .. } => false,
                    }),
                    "missing or mismatched edit for {section}.{key}: want {want_val}"
                );
            }
        }
        // Removing optional shortcuts produces Remove edits.
        let mut cleared = new.clone();
        cleared.shortcuts.extra_screenshot = None;
        cleared.shortcuts.extra_record = None;
        assert_eq!(
            edits_between(&new, &cleared),
            vec![
                Edit::Remove {
                    section: "shortcuts",
                    key: "extra_screenshot",
                },
                Edit::Remove {
                    section: "shortcuts",
                    key: "extra_record",
                },
            ]
        );
        // Identical settings produce no edits.
        assert!(edits_between(&new, &new).is_empty());
    }

    /// The writer's temporary never takes a file that is there already.
    #[test]
    fn a_temporary_name_that_is_taken_is_left_alone() {
        let dir = scratch("taken");
        let file = dir.join("settings.toml");
        let theirs: Vec<PathBuf> = (0..100)
            .map(|n| dir.join(format!("settings.toml.{}-{n}.tmp", std::process::id())))
            .collect();
        for t in &theirs {
            std::fs::write(t, "theirs").expect("seed");
        }
        let edit = Edit::Set {
            section: "screenshots",
            key: "mode",
            value: "\"window\"".into(),
        };
        write_values(&file, &[edit], |_| true).expect("written");
        for t in &theirs {
            assert_eq!(std::fs::read_to_string(t).ok().as_deref(), Some("theirs"));
        }
        assert_eq!(std::fs::read_dir(&dir).expect("list").count(), 101);
    }

    #[test]
    fn noop_write_skips_disk_rewrite_and_fsync() {
        use std::time::SystemTime;

        let dir = scratch("noop");
        let file = dir.join("settings.toml");
        let before = "[screenshots]\nmode = \"rectangle\"\n";
        std::fs::write(&file, before).expect("seed");
        let old_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .expect("open")
            .set_modified(old_time)
            .expect("set mtime");
        let stamped = std::fs::metadata(&file)
            .expect("meta")
            .modified()
            .expect("mtime");

        // Empty edit slice: returns parsed settings without rewriting the file.
        let got = write_values(&file, &[], |s| s.screenshots.mode == ModeName::Rectangle)
            .expect("empty noop");
        assert_eq!(got.screenshots.mode, ModeName::Rectangle);
        assert_eq!(
            std::fs::metadata(&file)
                .expect("meta")
                .modified()
                .expect("mtime"),
            stamped
        );

        // Edit setting a key to its already-present value: still no disk rewrite.
        let got = write_values(&file, &[set("screenshots", "mode", "\"rectangle\"")], |s| {
            s.screenshots.mode == ModeName::Rectangle
        })
        .expect("same-value noop");
        assert_eq!(got.screenshots.mode, ModeName::Rectangle);
        assert_eq!(
            std::fs::metadata(&file)
                .expect("meta")
                .modified()
                .expect("mtime"),
            stamped
        );

        // Validation failure still returns WouldNotRead without touching disk.
        let err = write_values(&file, &[], |_| false);
        assert!(matches!(err, Err(WriteError::WouldNotRead)));
        assert_eq!(
            std::fs::metadata(&file)
                .expect("meta")
                .modified()
                .expect("mtime"),
            stamped
        );
        assert_eq!(files(&dir), ["settings.toml"]);
    }
}
