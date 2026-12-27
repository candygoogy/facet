//! Fixed local names. No network-supplied filename is ever opened.

use crate::local::{self, pin, read};
use std::{fs::File, path::PathBuf};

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
        locks.push(local::lock(&dir, true)?);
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
        local::remove(&self.dir.join(name))
    }

    pub fn store(&self, name: &str, data: &[u8]) -> Result<()> {
        #[cfg(test)]
        let full = self.full && name == "pending";
        #[cfg(not(test))]
        let full = false;
        local::store(&self.dir, name, data, full)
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
