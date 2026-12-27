//! Fixed local names. No network-supplied filename is ever opened.

use crate::local::{pin, read, validate};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::PathBuf,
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
