//! The on-disk handoff from Setup to Core. An ordinary start does one
//! marker lookup. Setup replaces Core last, by a same-volume rename that
//! consumes its staged name. Neither rollback nor repair ever removes the
//! launch path or tries to overwrite the image that is running.

use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    time::{Duration, Instant},
};
use windows::{
    Win32::{Storage::FileSystem::*, System::Registry::*},
    core::{HSTRING, PCWSTR, w},
};

const ACTIVE: &str = ".facet-repair";
const STAGE: &str = ".facet-stage";
const RECEIPT: &str = ".facet-installed";
// The same order as installer/snip.iss. The uninstaller and shortcut
// never participate in a payload update.
const FILES: &[&str] = &[
    "facet-video.exe",
    "facet-update.exe",
    "THIRD-PARTY.txt",
    "LICENSE-MIT",
    "LICENSE-APACHE",
    "text-find.onnx",
    "text-read.onnx",
    "facet-ui.exe",
    "facet.exe",
];

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 => Err(invalid()),
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn pin_directory(path: &Path) -> io::Result<File> {
    let dir = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let meta = dir.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(invalid());
    }
    Ok(dir)
}

fn rename(old: &Path, new: &Path) -> io::Result<()> {
    // SAFETY: both paths live through the call. Never copy across volumes.
    unsafe {
        MoveFileExW(
            &HSTRING::from(old.as_os_str()),
            &HSTRING::from(new.as_os_str()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xffff))
}

fn retry<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        match f() {
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) && Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

// Use the same exclusive file as Setup and Uninstall. A Core started by
// Setup can reach here just before Setup's process releases its handle.
fn guard() -> io::Result<File> {
    let profile = std::env::var_os("LOCALAPPDATA").ok_or_else(invalid)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(Path::new(&profile).join("Facet.install.lock"))
}

/// Check for interrupted file replacement before using any sibling program.
pub fn repair_if_needed() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let app = exe.parent().ok_or_else(invalid)?;
    if !exists(&app.join(ACTIVE))? {
        return Ok(());
    }
    if !crate::pipe::regular_integrity() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let _guard = retry(guard)?;
    retry(|| recover(app, || register(app), |_| Ok(())))
}

// If Core was replaced, every installed file was already verified by
// Setup. Only the version string changes. Keep the existing key, its
// registered uninsNNN pair and all other registration values intact.
fn register(app: &Path) -> io::Result<()> {
    let mut key = HKEY::default();
    let mut path = vec![0u16; 32768];
    let mut bytes = (path.len() * 2) as u32;
    let version: Vec<u8> = env!("CARGO_PKG_VERSION")
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    // SAFETY: fixed key and value names. The byte counts match the live
    // buffers, including the terminating NUL. Only an opened key is closed.
    unsafe {
        RegOpenKeyExW(HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}_is1"),
            None, KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY, &mut key).ok()?;
        let result = (|| -> io::Result<()> {
            RegGetValueW(
                key,
                PCWSTR::null(),
                w!("Inno Setup: App Path"),
                RRF_RT_REG_SZ,
                None,
                Some(path.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
            .ok()?;
            let n = path.iter().position(|&v| v == 0).ok_or_else(invalid)?;
            let registered = String::from_utf16(&path[..n]).map_err(|_| invalid())?;
            if !registered
                .trim_end_matches('\\')
                .eq_ignore_ascii_case(&app.to_string_lossy())
            {
                return Err(invalid());
            }
            RegSetValueExW(key, w!("DisplayVersion"), None, REG_SZ, Some(&version)).ok()?;
            RegFlushKey(key).ok()?;
            Ok(())
        })();
        let _ = RegCloseKey(key);
        result
    }
}

// Every rename is repeatable. A new file still staged was never installed.
// A consumed backup was already restored. No cleanup while the marker is
// live: even an interruption in rollback leaves the remaining work intact.
fn recover(
    app: &Path,
    register: impl FnOnce() -> io::Result<()>,
    mut after: impl FnMut(&str) -> io::Result<()>,
) -> io::Result<()> {
    let active = app.join(ACTIVE);
    if !exists(&active)? {
        return Ok(());
    }
    let _app = pin_directory(app)?;
    let directory = pin_directory(&active)?;
    if !exists(&active.join("facet.exe.old"))? {
        return Err(invalid());
    }
    if exists(&active.join("facet.exe.new"))? {
        for name in FILES.iter().rev() {
            if exists(&active.join(format!("{name}.new")))? {
                continue;
            }
            let old = active.join(format!("{name}.old"));
            let dest = app.join(name);
            if exists(&old)? {
                rename(&old, &dest)?;
            } else if exists(&active.join(format!("{name}.absent")))? {
                if exists(&dest)? {
                    rename(&dest, &active.join(format!("{name}.new")))?;
                }
            } else if !exists(&dest)? {
                return Err(invalid());
            }
            after(name)?;
        }
    } else {
        for name in FILES {
            if exists(&active.join(format!("{name}.new")))? || !exists(&app.join(name))? {
                return Err(invalid());
            }
        }
        // The entire new payload is usable even if Windows cannot
        // update its listing yet. Keep the marker and withhold the
        // receipt so the next start can retry without losing the app.
        if register().is_err() {
            tracing::warn!("update: could not finish registration; will retry on next start");
            return Ok(());
        }
        after("registration")?;
        let receipt = active.join("version");
        if exists(&receipt)? {
            rename(&receipt, &app.join(RECEIPT))?;
        }
        after("receipt")?;
    }
    let stage = app.join(STAGE);
    drop(directory);
    rename(&active, &stage)?;
    after("retired")?;
    // Only fixed private files. A crash here leaves inert staging files
    // for the next Setup to remove, never a partial live installation.
    for name in FILES {
        for suffix in ["new", "old", "absent"] {
            let _ = fs::remove_file(stage.join(format!("{name}.{suffix}")));
        }
    }
    let _ = fs::remove_file(stage.join("version"));
    let _ = fs::remove_dir(stage);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Install(PathBuf);

    impl Drop for Install {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture(case: &str, missing: &[&str], replacements: usize) -> Install {
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
        let app = root
            .join("tmp")
            .join(format!("facet-repair-{}-{case}", std::process::id()));
        let stage = app.join(STAGE);
        fs::create_dir_all(&stage).unwrap();
        for name in FILES {
            if missing.contains(name) {
                fs::write(stage.join(format!("{name}.absent")), "1").unwrap();
            } else {
                fs::write(app.join(name), "old").unwrap();
                fs::hard_link(app.join(name), stage.join(format!("{name}.old"))).unwrap();
            }
            fs::write(stage.join(format!("{name}.new")), "new").unwrap();
        }
        for keep in ["unins001.exe", "unins001.dat", "Facet.lnk", "key"] {
            fs::write(app.join(keep), "old").unwrap();
        }
        fs::write(stage.join("version"), "new").unwrap();
        let active = app.join(ACTIVE);
        rename(&stage, &active).unwrap();
        for name in &FILES[..replacements] {
            rename(&active.join(format!("{name}.new")), &app.join(name)).unwrap();
        }
        Install(app)
    }

    fn check(app: &Path, missing: &[&str], new: bool) {
        assert!(!app.join(ACTIVE).exists());
        for name in FILES {
            if !new && missing.contains(name) {
                assert!(!app.join(name).exists());
            } else {
                assert_eq!(
                    fs::read_to_string(app.join(name)).unwrap(),
                    if new { "new" } else { "old" },
                    "{name}"
                );
            }
        }
        for keep in ["unins001.exe", "unins001.dat", "Facet.lnk"] {
            assert_eq!(fs::read_to_string(app.join(keep)).unwrap(), "old");
        }
        assert_eq!(
            fs::read_to_string(app.join("key")).unwrap(),
            if new { "new" } else { "old" }
        );
        assert_eq!(app.join(RECEIPT).exists(), new);
    }

    #[test]
    fn interruption_at_each_replacement_and_each_recovery_step() {
        let models = ["text-find.onnx", "text-read.onnx"];
        for missing in [&models[..0], &models[..1], &models[1..], &models[..]] {
            for i in 0..=FILES.len() {
                let committed = i == FILES.len();
                // Stop after each restored file, or between version, receipt
                // and marker removal. The extra pass lets recovery finish.
                for stop in 0..=if committed { 3 } else { i + 1 } {
                    let app = fixture("steps", missing, i);
                    let app = &app.0;
                    let register = || fs::write(app.join("key"), "new");
                    let mut steps = 0;
                    let result = recover(app, register, |_| {
                        steps += 1;
                        if steps == stop {
                            Err(io::ErrorKind::Interrupted.into())
                        } else {
                            Ok(())
                        }
                    });
                    assert_eq!(result.is_err(), stop > 0);
                    recover(app, register, |_| Ok(())).unwrap();
                    check(app, missing, committed);
                }
            }
        }
    }

    #[test]
    fn a_full_registry_keeps_the_new_payload_but_withholds_success_until_retry() {
        let app = fixture("registration", &[], FILES.len());
        let app = &app.0;
        recover(app, || Err(io::ErrorKind::StorageFull.into()), |_| Ok(())).unwrap();
        assert!(app.join(ACTIVE).exists() && !app.join(RECEIPT).exists());
        assert_eq!(fs::read_to_string(app.join("key")).unwrap(), "old");
        recover(app, || fs::write(app.join("key"), "new"), |_| Ok(())).unwrap();
        check(app, &[], true);
    }

    #[test]
    fn a_denied_replacement_at_any_file_restores_the_entire_previous_version() {
        for (index, name) in FILES.iter().enumerate() {
            let app = fixture("denied", &[], index);
            let app = &app.0;
            let dest = app.join(name);
            let lock = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ.0)
                .open(&dest)
                .unwrap();
            let staged = app.join(ACTIVE).join(format!("{name}.new"));
            assert!(rename(&staged, &dest).is_err());
            recover(app, || panic!("partial install"), |_| Ok(())).unwrap();
            check(app, &[], false);
            drop(lock);
        }
    }

    #[test]
    fn locked_replacement_keeps_the_only_original_until_it_can_be_restored() {
        let app = fixture("locked", &[], 2);
        let app = &app.0;
        let path = app.join(FILES[0]);
        let lock = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(&path)
            .unwrap();
        let restore = || recover(app, || panic!("partial install"), |_| Ok(()));
        assert!(restore().is_err());
        assert_eq!(
            fs::read_to_string(app.join(ACTIVE).join(format!("{}.old", FILES[0]))).unwrap(),
            "old"
        );
        drop(lock);
        restore().unwrap();
        check(app, &[], false);
    }
}
