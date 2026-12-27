//! Fixed local names. No network-supplied filename is ever opened.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_LIST_DIRECTORY, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use crate::{Failure::*, Result, release};

pub const SETUP: &str = "setup.exe";
pub const OFFER: &str = "offer.json";
pub const STATE: &str = "state.json";
pub const ATTEMPT: &str = "checked";

pub struct Cache {
    pub dir: PathBuf,
    pub locks: Vec<File>,
    #[cfg(test)]
    pub full: bool,
}

impl Cache {
    pub fn open(dir: PathBuf) -> Result<Self> {
        // Walk from the drive down. Pin each directory against rename before
        // opening the next. Reject junctions and symlinks, including at the leaf.
        let mut locks = Vec::new();
        let mut path = PathBuf::new();
        for part in dir.components() {
            path.push(part);
            match part {
                Component::Prefix(p) if matches!(p.kind(), std::path::Prefix::Disk(_)) => continue,
                Component::RootDir => continue,
                Component::Normal(_) => {}
                _ => return Err(Disk),
            }
            if let Err(e) = fs::symlink_metadata(&path) {
                if e.kind() != io::ErrorKind::NotFound {
                    return Err(Disk);
                }
                match fs::create_dir(&path) {
                    Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(Disk),
                    _ => {}
                }
            }
            let handle = OpenOptions::new()
                .access_mode(FILE_LIST_DIRECTORY.0)
                // Atomic replacement of a child needs write sharing on its
                // parent. No delete sharing: the directory stays at this path.
                .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&path)
                .map_err(|_| Disk)?;
            validate(&handle, true)?;
            locks.push(handle);
        }
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(dir.join("update.lock"))
            .map_err(|e| {
                if e.raw_os_error() == Some(32) {
                    Busy
                } else {
                    Disk
                }
            })?;
        validate(&guard, false)?;
        locks.push(guard);
        Ok(Self {
            dir,
            locks,
            #[cfg(test)]
            full: false,
        })
    }

    pub fn load(&self, name: &str) -> Result<Vec<u8>> {
        read(&self.dir.join(name), 32 * 1024).map(|(_, data)| data)
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.dir.join(name)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => Err(Disk),
        }
    }

    // Never truncate an existing path (including a planted hard link). A
    // cancelled or failed transfer cannot leave a partial installer marked ready.
    pub fn store(&self, name: &str, data: &[u8]) -> Result<()> {
        let temp = self.dir.join("pending");
        self.remove("pending")?;
        let write = || -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(0)
                .open(&temp)?;
            #[cfg(test)]
            if self.full && name == SETUP {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            file.write_all(data)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, self.dir.join(name))
        };
        write().map_err(|_| {
            let _ = self.remove("pending");
            Disk
        })
    }

    /// The caller holds this very handle through CreateProcessW. A second
    /// check here also covers the entire time between Download and Install.
    pub fn verified(&self, size: u64, hash: [u8; 32]) -> Result<File> {
        let (file, bytes) = read(&self.dir.join(SETUP), size)?;
        if bytes.len() as u64 != size {
            return Err(Truncated);
        }
        if release::hash(&bytes)? != hash {
            return Err(Hash);
        }
        Ok(file)
    }
}

fn validate(file: &File, directory: bool) -> Result<()> {
    let meta = file.metadata().map_err(|_| Disk)?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || meta.is_dir() != directory
        || (!directory && !meta.is_file())
    {
        return Err(Disk);
    }
    Ok(())
}

fn read(path: &Path, limit: u64) -> Result<(File, Vec<u8>)> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|_| Disk)?;
    validate(&file, false)?;
    let len = file.metadata().map_err(|_| Disk)?.len();
    if len > limit {
        return Err(TooLarge);
    }
    let mut data = Vec::new();
    data.try_reserve_exact(len as usize).map_err(|_| Disk)?;
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|_| Disk)?;
    if data.len() as u64 > limit {
        return Err(TooLarge);
    }
    Ok((file, data))
}
