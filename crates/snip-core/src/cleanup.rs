//! `facet.exe uninstall-cleanup`: what the uninstaller runs before it
//! removes the files. Core has been ended first; then every Windows setting the journal
//! records goes back, and the keys Facet created go.

use std::path::Path;

use snip_win::screenclip::{self, AlwaysStatus};
use snip_win::{Journal, Store};
use snip_win::{notification, windows_records};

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
/// For other journals restore the screenclip and notification handlers first so their
/// empty keys go too, then restore the remaining settings by their recorded keys.
/// Safe to run again.
/// A missing journal is an empty one; nothing is created in `data_dir`.
///
/// Goes on after a value that does not take, and returns the first failure, as text.
pub fn undo_system_changes(data_dir: &Path, store: &mut dyn Store) -> Result<Undone, String> {
    let mut journal = Journal::open(&data_dir.join("journal.toml")).map_err(|e| e.to_string())?;
    let registered = screenclip::is_registered(store);
    if let Some(result) = journal.restore_installation(store) {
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

/// Removes Windows' notification and startup preferences for Facet and only the tray
/// records that match the running `facet.exe`. The journal does not track these.
pub fn remove_windows_records(exe: &Path, store: &mut dyn Store) {
    windows_records::remove(store, exe);
}
