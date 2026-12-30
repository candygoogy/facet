//! Per-user Open with entries, independent of default applications.

use std::path::Path;

use crate::{Footprint, Store, WinError};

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

fn entries(exe: &str) -> Vec<Entry> {
    let mut list = Vec::new();
    let mut add = |key: &str, name, data: &str| {
        list.push(Entry {
            key: format!(r"{ROOT}\{key}"),
            name,
            data: data.to_owned(),
        });
    };
    let command = format!(r#""{exe}" --open-with "%1""#);
    let icon = format!(r#""{exe}",0"#);
    for base in [CLASS, APP] {
        add(&format!(r"{base}\shell\open\command"), "", &command);
    }
    add(CLASS, "", "Facet media");
    add(APP, "FriendlyAppName", "Facet");
    for base in [CLASS, APP] {
        add(&format!(r"{base}\DefaultIcon"), "", &icon);
        let verb = format!(r"{base}\shell\open");
        add(&verb, "MultiSelectModel", "Document");
    }
    for &(ext, _) in TYPES {
        add(&format!(r"{APP}\SupportedTypes"), ext, "");
        add(&format!(r"{ext}\OpenWithProgids"), CLASS, "");
    }
    list
}

// Include intermediate keys created by RegSetKeyValueW.
fn keys(entries: &[Entry]) -> Vec<&str> {
    let mut paths = std::collections::BTreeSet::new();
    for entry in entries {
        let mut key = entry.key.as_str();
        while key != ROOT && paths.insert(key) {
            key = key.rsplit_once('\\').map_or(ROOT, |(parent, _)| parent);
        }
    }
    paths.into_iter().collect()
}

/// Shared extension keys that may remain empty after uninstall.
pub fn shared_key(key: &str) -> bool {
    TYPES.iter().any(|(ext, _)| {
        key == format!(r"{ROOT}\{ext}") || key == format!(r"{ROOT}\{ext}\OpenWithProgids")
    })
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

/// Check before any write. Facet creates its commands first and removes
/// them last, so a failed run still identifies its installation on retry.
fn commands(store: &dyn Store, exe: &Path) -> Result<Option<bool>, WinError> {
    let mut present = false;
    for base in [CLASS, APP] {
        let key = format!(r"{ROOT}\{base}\shell\open\command");
        if let Some(command) = store.read_registration(&key, "")? {
            let other = command
                .strip_prefix('"')
                .and_then(|s| s.split_once('"'))
                .map(|(p, _)| Path::new(p))
                .filter(|p| p.is_absolute());
            if !other.is_some_and(|p| {
                p.as_os_str().eq_ignore_ascii_case(exe.as_os_str())
                    || matches!(p.try_exists(), Ok(false))
            }) {
                return Ok(None);
            }
            present = true;
        }
    }
    Ok(Some(present))
}

/// Set or remove only Facet's values. Setup also cleans up empty private
/// keys left by an interrupted removal. Ordinary startup does no such work.
pub fn apply(
    store: &mut dyn Store,
    exe: &Path,
    on: bool,
    setup: bool,
    changed: impl FnOnce(),
) -> Result<(), WinError> {
    let path = exe
        .to_str()
        .filter(|s| exe.is_absolute() && !s.contains(['"', '\0']))
        .ok_or_else(|| WinError::failed("Open with: invalid application path"))?;
    let present = match commands(store, exe)? {
        None if on => return Err(WinError::failed("Another installation owns Open with")),
        None => return Ok(()),
        Some(false) if !on && !setup => return Ok(()),
        Some(present) => present,
    };
    let mut list = entries(path);
    if !on {
        list.reverse();
    }
    let mut wrote = false;
    let result = (|| {
        for e in list.iter().filter(|_| on || present) {
            let want = on.then_some(e.data.as_str());
            if store.read_registration(&e.key, e.name)?.as_deref() == want {
                continue;
            }
            wrote = true;
            store.write(&e.key, e.name, want);
            if store.read_registration(&e.key, e.name)?.as_deref() != want {
                return Err(WinError::failed("Windows refused the Open with change"));
            }
        }
        if !on {
            // RegDeleteKeyW removes a value that arrived after an empty check.
            // Never prune a shared extension, OpenWithProgids or Applications.
            let owned = [CLASS, APP].map(|base| format!(r"{ROOT}\{base}"));
            for key in keys(&list).into_iter().rev() {
                if owned.iter().any(|prefix| key.starts_with(prefix)) {
                    store.prune_owned(key)?;
                }
            }
        }
        Ok(())
    })();
    if wrote {
        changed();
    }
    result
}

#[cfg(test)]
mod tests;
