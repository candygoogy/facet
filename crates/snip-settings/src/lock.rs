//! The settings lock: a named mutex that Core and `snip-ui` both hold around a write's
//! read-edit-rename, so neither renames a copy over keys the other has just written.

use std::path::Path;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::core::HSTRING;

/// The longest a writer waits for the other. A write takes milliseconds, but each holds the
/// lock through an fsync, which on a busy disk took over 400 ms in tests; at 500 ms a writer
/// went ahead and a key the other had just written was lost. A holder that died
/// frees it at once (an abandoned mutex), so only a live, stuck holder makes a writer wait
/// this long; it then goes ahead without the lock rather than hang the settings window.
const WAIT: Duration = Duration::from_secs(5);

/// The lock, held until dropped.
pub(crate) struct Held(HANDLE);

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a mutex handle this thread owns (the wait succeeded); it is
        // released and closed once, here.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Takes the lock of the settings file at `path`, waiting at most `WAIT`. `None` (logged)
/// if the mutex cannot be made or the wait runs out: the caller writes without it.
pub(crate) fn take(path: &Path) -> Option<Held> {
    let name = HSTRING::from(private_name(path));
    // SAFETY: plain call with a valid name; the handle is closed below or by `Held`.
    let handle = match unsafe { CreateMutexW(None, false, &name) } {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!("settings lock not made ({e}); writing without it");
            return None;
        }
    };
    let ms = u32::try_from(WAIT.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: `handle` is a valid mutex handle.
    let r = unsafe { WaitForSingleObject(handle, ms) };
    // An abandoned mutex (the other writer died holding it) is owned now, like a free one.
    if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
        return Some(Held(handle));
    }
    tracing::warn!(
        "settings lock still held after {} ms (wait {:#x}); writing without it",
        WAIT.as_millis(),
        r.0
    );
    // SAFETY: not owned, so only closed.
    let _ = unsafe { CloseHandle(handle) };
    None
}

/// The mutex's name for `path` in Facet's private namespace, which no lower program and no
/// other account can take first (`snip_names::private`); the session name ([`name`]) when
/// that namespace cannot be made.
fn private_name(path: &Path) -> String {
    let session = name(path);
    let short = session.strip_prefix(r"Local\").unwrap_or(&session);
    snip_names::private(short).unwrap_or(session)
}

/// The mutex's session name for `path`: in the session's namespace and named after the file (the
/// file is the user's own, so the lock is too), as a hash, since a name holds no `\`.
fn name(path: &Path) -> String {
    // FNV-1a: the same in every build, unlike `DefaultHasher`, so Core and `snip-ui` agree.
    // Stream directly over chars to avoid allocating intermediate normalized strings.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut buf = [0u8; 4];
    for c in path.to_string_lossy().chars() {
        let c = if c == '/' { '\\' } else { c };
        if c.is_ascii() {
            let b = c.to_ascii_lowercase() as u8;
            hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        } else {
            for lc in c.to_lowercase() {
                for &b in lc.encode_utf8(&mut buf).as_bytes() {
                    hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
                }
            }
        }
    }
    format!(r"Local\Facet-settings-{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_is_the_files_whatever_its_case_or_slashes() {
        let a = name(Path::new(r"C:\Users\u\AppData\Roaming\Facet\settings.toml"));
        assert_eq!(
            a,
            name(Path::new("c:/users/U/AppData/Roaming/Facet/settings.toml"))
        );
        assert_ne!(
            a,
            name(Path::new(r"C:\Users\v\AppData\Roaming\Facet\settings.toml"))
        );
        assert!(a.starts_with(r"Local\Facet-settings-") && !a[6..].contains('\\'));
    }

    /// The lock is not the session name a lower program could hold first.
    #[test]
    fn the_lock_lives_in_the_private_namespace() {
        let path = Path::new(r"C:\Users\u\AppData\Roaming\Facet\settings.toml");
        let private = private_name(path);
        assert!(private.starts_with(r"Facet\Facet-settings-"), "{private}");
        assert!(!private.starts_with("Local"));
    }
}
