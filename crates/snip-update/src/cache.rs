//! Fixed local names. No network-supplied filename is ever opened.

use crate::local::{self, pin, read};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

use crate::{Failure::*, Result, release};

pub const SETUP: &str = "facet-update-package.exe";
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
        let mut locks = pin(&dir, true)?;
        locks.push(lock(&dir)?);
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
        remove(&self.dir.join(name))
    }

    /// Use one temporary file under the job lock. Never truncate a pre-existing path.
    pub fn store(&self, name: &str, data: &[u8]) -> Result<()> {
        let temp = self.dir.join("pending");
        remove(&temp)?;
        let write = || -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(0)
                .open(&temp)?;
            #[cfg(test)]
            if self.full && name == "pending" {
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            file.write_all(data)?;
            file.sync_all()?;
            drop(file);
            if name != "pending" {
                fs::rename(&temp, self.dir.join(name))?;
            }
            Ok(())
        };
        write().map_err(|_| {
            let _ = remove(&temp);
            Disk
        })
    }

    /// The caller holds this very handle through CreateProcessW. A second
    /// check here also covers the entire time between Download and Install.
    pub fn verified(&self, size: u64, hash: [u8; 32]) -> Result<File> {
        self.verify_file(SETUP, size, hash)
    }

    pub fn verify_file(&self, name: &str, size: u64, hash: [u8; 32]) -> Result<File> {
        let (file, bytes) = read(&self.dir.join(name), size)?;
        if bytes.len() as u64 != size {
            return Err(Truncated);
        }
        if release::hash(&bytes)? != hash {
            return Err(Hash);
        }
        Ok(file)
    }
}

fn lock(dir: &Path) -> Result<File> {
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
    local::validate(&guard, false)?;
    Ok(guard)
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(Disk),
    }
}
