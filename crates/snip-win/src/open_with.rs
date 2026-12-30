//! Per-user Open with entries. Setup asks Core to write them once, after replacing
//! the files. A separate journal keeps upgrades out of a running Core's settings.

use std::path::Path;

use crate::{Footprint, Journal, Store, WinError};

/// What Explorer can hand us. Each document gets its own launch and window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Media {
    /// Decode on the picture worker.
    Picture,
    /// Open with the video helper.
    Clip,
}

/// One list for the picker, registration and dispatch. Extensions include the dot.
pub const TYPES: &[(&str, Media)] = &[
    (".png", Media::Picture),
    (".jpg", Media::Picture),
    (".jpeg", Media::Picture),
    (".bmp", Media::Picture),
    (".webp", Media::Picture),
    (".mp4", Media::Clip),
];

/// Classify without opening the file. The decoder still checks its contents.
pub fn media(path: &Path) -> Option<Media> {
    let ext = path.extension()?;
    TYPES
        .iter()
        .find_map(|(name, kind)| ext.eq_ignore_ascii_case(&name[1..]).then_some(*kind))
}

/// The Open a picture dialog never offers a video.
pub fn picture_filter() -> String {
    TYPES
        .iter()
        .filter(|(_, kind)| *kind == Media::Picture)
        .map(|(ext, _)| format!("*{ext}"))
        .collect::<Vec<_>>()
        .join(";")
}

const ROOT: &str = r"HKCU\Software\Classes";
const CLASS: &str = "Facet.Media";
const APP: &str = r"Applications\facet.exe";

struct Entry {
    key: String,
    name: &'static str,
    data: String,
}

impl Entry {
    fn id(&self) -> String {
        format!("{}:{}", self.key, self.name)
    }
}

fn entries(exe: &str) -> Vec<Entry> {
    let mut list = Vec::new();
    let mut add = |key: &str, name, data: &str| {
        list.push(Entry {
            key: format!(r"{ROOT}\{key}"),
            name,
            data: data.to_owned(),
        });
    };
    add(CLASS, "", "Facet media");
    add(APP, "FriendlyAppName", "Facet");
    for base in [CLASS, APP] {
        add(
            &format!(r"{base}\DefaultIcon"),
            "",
            &format!(r#""{exe}",0"#),
        );
        add(
            &format!(r"{base}\shell\open"),
            "MultiSelectModel",
            "Document",
        );
        add(
            &format!(r"{base}\shell\open\command"),
            "",
            &format!(r#""{exe}" --open-with "%1""#),
        );
    }
    for &(ext, _) in TYPES {
        add(&format!(r"{APP}\SupportedTypes"), ext, "");
        add(&format!(r"{ext}\OpenWithProgids"), CLASS, "");
    }
    list
}

// Include intermediate keys created by RegSetKeyValueW. An empty .png or shell
// key that existed before install must still exist afterwards.
fn keys(entries: &[Entry]) -> Vec<&str> {
    let mut keys = Vec::new();
    for entry in entries {
        let mut key = entry.key.as_str();
        while key != ROOT {
            keys.push(key);
            let Some((parent, _)) = key.rsplit_once('\\') else {
                break;
            };
            key = parent;
        }
    }
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// Include every key and value in regsnap, including the shared extension keys.
pub fn footprint(fp: &mut Footprint) {
    let list = entries("");
    for key in keys(&list) {
        fp.key(key);
    }
    for entry in list {
        fp.value(&entry.key, entry.name);
    }
}

/// Match Setup's HandElevated guard. A split-token administrator must
/// register from the normal desktop, never from the raised process.
pub fn normal_rights() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TokenElevationType,
        TokenElevationTypeDefault, TokenElevationTypeLimited,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = HANDLE::default();
    let mut kind = TOKEN_ELEVATION_TYPE::default();
    let mut returned = 0;
    // SAFETY: query this process only. The writable structure and size
    // match TokenElevationType. Close only a successfully opened handle.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let read = GetTokenInformation(
            token,
            TokenElevationType,
            Some((&raw mut kind).cast()),
            size_of_val(&kind) as u32,
            &mut returned,
        );
        let _ = CloseHandle(token);
        read.is_ok() && (kind == TokenElevationTypeDefault || kind == TokenElevationTypeLimited)
    }
}

/// Register an installed executable. Never run this on a normal launch.
/// The caller notifies Explorer after success or rollback.
pub fn install(file: &Path, store: &mut dyn Store, exe: &Path) -> Result<(), WinError> {
    let exe = exe
        .to_str()
        .filter(|s| exe.is_absolute() && !s.contains(['"', '\0']))
        .ok_or_else(|| WinError::failed("Open with: invalid application path"))?;
    let mut journal = Journal::open(file)?;
    let list = entries(exe);
    let mut changes = Vec::new();
    for e in &list {
        let old = store.read_original(&e.key, e.name, false)?;
        if journal.recorded(&e.id()).is_none() || old.0.as_ref() != Some(&e.data) {
            changes.push((e.id(), e, old));
        }
    }
    // Record key ownership as metadata, never as a value in a shared key.
    // The entire set, including typed originals, reaches disk before the first write.
    let absent: Vec<_> = keys(&list)
        .into_iter()
        .filter(|key| !store.has_key(key))
        .collect();
    let originals = changes
        .iter_mut()
        .map(|(id, e, old)| (id.as_str(), e.key.as_str(), e.name, std::mem::take(old)));
    let markers = absent
        .iter()
        .map(|key| (*key, "absent", *key, (None, None)));
    journal.record_originals(originals.chain(markers))?;
    for (id, e, _) in changes {
        if let Err(error) = journal.change(store, &id, &e.key, e.name, Some(&e.data)) {
            restore(&mut journal, store)?;
            return Err(error);
        }
    }
    Ok(())
}

/// Restore first-install values after any number of upgrades. A failed
/// restoration leaves its entry and the key ownership records for a retry.
pub fn uninstall(file: &Path, store: &mut dyn Store) -> Result<(), WinError> {
    let mut journal = Journal::open(file)?;
    restore(&mut journal, store)?;
    match std::fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(WinError::from_io("Open with: remove journal", &e)),
    }
}

fn restore(journal: &mut Journal, store: &mut dyn Store) -> Result<(), WinError> {
    let list = entries("");
    let keys = keys(&list);
    let mut values = Vec::new();
    let mut absent = Vec::new();
    for id in journal.pending() {
        let target = journal.recorded(&id);
        if keys.contains(&id.as_str()) && target == Some(("absent", id.as_str())) {
            absent.push(id);
        } else if list
            .iter()
            .any(|e| e.id() == id && target == Some((&e.key, e.name)))
        {
            values.push(id);
        } else {
            return Err(WinError::failed("Open with: unknown journal entry"));
        }
    }
    journal.restore_together(store, values.iter().rev().map(String::as_str))?;
    absent.sort_unstable();
    for key in absent.iter().rev() {
        store.remove_empty_key(key);
    }
    // Retire the metadata only after all real values have been restored.
    struct Markers;
    impl Store for Markers {
        fn read(&self, _: &str, _: &str) -> Option<String> {
            None
        }
        fn write(&mut self, _: &str, _: &str, _: Option<&str>) {}
    }
    journal.restore_together(&mut Markers, absent.iter().map(String::as_str))
}

#[cfg(test)]
mod tests;
