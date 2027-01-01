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
pub(crate) const TYPES: &[(&str, Media)] = &[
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
pub(crate) fn picture_filter() -> String {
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

/// Shared keys that may remain empty after uninstall.
pub fn shared_key(key: &str) -> bool {
    key == format!(r"{ROOT}\Applications")
        || TYPES.iter().any(|(ext, _)| {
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

// Command lines created by Facet quote the executable. An inaccessible
// path is not evidence that the other installation has gone away.
fn other_copy(store: &dyn Store, base: &str, exe: &Path) -> bool {
    let cmd = match store.read_command(&format!(r"{base}\shell\open\command")) {
        Ok(Some(cmd)) => cmd,
        Ok(None) => return false,
        Err(_) => return true,
    };
    let Some((path, _)) = cmd.strip_prefix('"').and_then(|s| s.split_once('"')) else {
        return false;
    };
    let path = Path::new(path);
    path.is_absolute()
        && !path.as_os_str().eq_ignore_ascii_case(exe.as_os_str())
        && !matches!(path.try_exists(), Ok(false))
}

/// Core is the only writer. Off also prunes empty private keys
/// from interrupted removals, even if all the values are already gone.
pub fn apply(
    store: &mut dyn Store,
    exe: &Path,
    on: bool,
    changed: impl FnOnce(),
) -> Result<(), WinError> {
    let path = exe
        .to_str()
        .filter(|s| exe.is_absolute() && !s.contains(['"', '\0']))
        .ok_or_else(|| WinError::failed("Open with: invalid application path"))?;
    let [class, app] = [CLASS, APP].map(|base| format!(r"{ROOT}\{base}"));
    let keep_class = other_copy(store, &class, exe);
    let keep_app = other_copy(store, &app, exe);
    let mut result = Ok(());
    // Off leaves the other copy's entries alone. This one has none there.
    if on && (keep_class || keep_app) {
        return Err(WinError::failed("Another installation owns Open with"));
    }
    let list = entries(path);
    let mut changes = Vec::new();
    for e in &list {
        // The extension ProgIDs refer to the class, not the application branch.
        let application = e.key.starts_with(&app);
        if (application && keep_app) || (!application && keep_class) {
            continue;
        }
        let current = store.read_registration(&e.key, e.name);
        // Preflight every slot before enabling. Off accepts even unreadable
        // or non-text data in our own names, and never needs a command.
        let needed = match current {
            Ok(data) => data.as_deref() != on.then_some(e.data.as_str()),
            Err(error) if on => return Err(error),
            Err(_) => true,
        };
        if needed {
            changes.push(e);
        }
    }
    if !on {
        changes.reverse();
    }
    for e in &changes {
        let want = on.then_some(e.data.as_str());
        store.write(&e.key, e.name, want);
        if !matches!(store.read_registration(&e.key, e.name), Ok(data) if data.as_deref() == want) {
            result = Err(WinError::failed("Windows refused the Open with change"));
            if on {
                break;
            }
        }
    }
    if !on {
        // RegDeleteKeyW can erase a new value after the empty check. Never
        // prune a shared extension, OpenWithProgids or Applications key.
        for key in keys(&list).into_iter().rev() {
            if (!keep_class && key.starts_with(&class)) || (!keep_app && key.starts_with(&app)) {
                result = result.and(store.prune_owned(key));
            }
        }
    }
    if !changes.is_empty() {
        changed();
    }
    result
}

#[cfg(test)]
mod tests;
