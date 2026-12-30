//! A temporary recording has its own directory. One handle owns the result
//! through remux, review or delivery, then a later Core can claim it.
//! The Windows directory read-only bit means "keep until shown". Unlike
//! renaming a file or its parent, changing that bit works even with an
//! exclusively open movie. It doesn't make files in the directory read-only.

use std::fs::{self, File};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
};

/// Only immediate children of the temporary recordings folder use this format.
pub fn job_name(dir: &Path) -> bool {
    dir.file_name()
        .and_then(|s| s.to_str())
        .and_then(|name| name.strip_prefix("Facet-"))
        .is_some_and(|id| id.len() == 24 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Do not create or sweep recordings through a junction or symlink.
pub fn check_root(root: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(root)?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

/// Reserve a fresh directory, even if the clock went backwards or a name
/// is in use by another helper. Never reuse an earlier job's state.
pub fn reserve(root: &Path) -> io::Result<PathBuf> {
    check_root(root)?;
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let mut id = now.as_nanos() as u64;
    loop {
        let path = root.join(format!("Facet-{:08x}{id:016x}", std::process::id()));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => id = id.wrapping_add(1),
            Err(e) => return Err(e),
        }
    }
}

/// Exclusive against other owners, including the sweep, but readers can list the files.
pub struct ClipFolder(File);

impl ClipFolder {
    /// Never follow a junction, or take ownership of an ordinary directory.
    pub fn claim(dir: &Path) -> io::Result<Self> {
        if !job_name(dir) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let file = File::options()
            // Deny only another owner's DELETE access. Denying writes
            // would also block the remux from renaming a child here.
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(dir)?;
        let meta = file.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self(file))
    }

    /// The recorder has closed a usable clip, even if remux is still to come.
    pub fn keep(&self) -> io::Result<()> {
        self.set_pending(true)
    }

    /// A review, ordinary delivery or visible recovery card starts the day.
    /// If either operation fails, the clip remains pending.
    pub fn shown(&self, now: SystemTime) -> io::Result<()> {
        self.0.set_modified(now)?;
        self.set_pending(false)
    }

    fn set_pending(&self, pending: bool) -> io::Result<()> {
        let mut permissions = self.0.metadata()?.permissions();
        permissions.set_readonly(pending);
        self.0.set_permissions(permissions)
    }

    /// None while a recording waits to be shown.
    pub fn expires_from(&self) -> io::Result<Option<SystemTime>> {
        let meta = self.0.metadata()?;
        if meta.permissions().readonly() {
            Ok(None)
        } else {
            meta.modified().map(Some)
        }
    }
}
