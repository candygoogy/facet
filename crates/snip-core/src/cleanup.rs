//! `facet.exe uninstall-cleanup`: what the uninstaller runs before it
//! removes the files. Core has been ended first; then every Windows setting the journal
//! records goes back, and the keys Facet (or the copy named snip) created go.

use std::path::Path;

use snip_win::screenclip::{self, AlwaysStatus};
use snip_win::{Journal, Store};
use snip_win::{legacy, notification, windows_records};

/// What [`undo_system_changes`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undone {
    /// Where the "Always use this tool for Win+Shift+S" switch stands afterwards:
    /// [`AlwaysStatus::NeedsUserStep`] with [`screenclip::CHOOSE_SNIPPING_TOOL`] when Windows
    /// still opens `ms-screenclip:` links in snip, which only the user can change.
    pub always: AlwaysStatus,
    /// snip's `ms-screenclip:` handler was registered and is gone now: the shell should hear
    /// that associations changed.
    pub handler_removed: bool,
}

/// Puts back every Windows setting recorded in the journal of `data_dir`, in `store`.
/// A current installation keeps all originals through one final checkpoint.
/// Older or mixed journals use the original order and individual checkpoints. First
/// the "always" switch's values ([`screenclip::disable`], which also removes the keys it
/// created, as [`Journal::restore_all`] alone would not), then everything else (the PrtScn
/// setting, the startup entry), restored by the keys they were recorded for, the names of
/// the copy named snip included; last snip's emptied keys go
/// ([`legacy::remove_legacy_keys`]). Safe to run again: with nothing recorded it changes nothing.
/// A missing journal is an empty one; nothing is created in `data_dir`.
///
/// Goes on after a value that does not take, and returns the first failure, as text.
pub fn undo_system_changes(data_dir: &Path, store: &mut dyn Store) -> Result<Undone, String> {
    let mut journal = Journal::open(&data_dir.join("journal.toml")).map_err(|e| e.to_string())?;
    let registered = screenclip::is_registered(store);
    if let Some(result) = journal.restore_installation(store) {
        legacy::remove_legacy_keys(store);
        result.map_err(|e| e.to_string())?;
        return Ok(Undone {
            always: screenclip::status(store),
            handler_removed: registered && !screenclip::is_registered(store),
        });
    }
    let always = screenclip::disable(&mut journal, store);
    // The notification's click handler, which also removes the keys it created.
    let notification = notification::disable(&mut journal, store);
    let rest = journal.restore_all(store);
    legacy::remove_legacy_keys(store);
    let handler_removed = registered && !screenclip::is_registered(store);
    if let AlwaysStatus::Failed(why) = &always {
        return Err(format!("ms-screenclip handler: {why}"));
    }
    notification.map_err(|why| format!("notification click handler: {why}"))?;
    rest.map_err(|e| e.to_string())?;
    Ok(Undone {
        always,
        handler_removed,
    })
}

/// Removes what Windows itself keeps about Facet and the copy named snip, which no journal
/// records: the per-app notification settings, Task Manager's startup
/// on/off, and the tray icon settings of the program at `exe` (the running facet.exe, the
/// one being uninstalled) and of snip's program in the folder beside it, where the copy
/// named snip was installed. Other programs' tray icon settings stay. Safe to run again.
pub fn remove_windows_records(exe: &Path, store: &mut dyn Store) {
    let legacy = exe
        .parent()
        .and_then(Path::parent)
        .map(|programs| programs.join("snip").join("snip.exe"));
    let mut programs = vec![exe];
    programs.extend(legacy.as_deref());
    windows_records::remove(store, &programs);
}
