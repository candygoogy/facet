//! Only the two distributed files, checked in memory before passing the very same
//! bytes to RTen. No paths, external tensor files or other inputs from the model.

use std::fmt::Write;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use rten::{Model, ModelOptions};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

pub(super) struct Weights {
    name: &'static str,
    bytes: usize,
    sha256: &'static str,
}

pub(super) const FINDER: Weights = Weights {
    name: "text-find.onnx",
    bytes: 935_868,
    sha256: "1c0bd6ff3d9097ce91df309fa0b789198019cd99aeaaa784cacd1be836766187",
};
pub(super) const READER: Weights = Weights {
    name: "text-read.onnx",
    bytes: 10_636_321,
    sha256: "d6e8814f0fad88025bf666a778b5c282b41f1b7592e6a1629604a15c56585293",
};

impl Weights {
    fn accepts(&self, data: &[u8]) -> bool {
        if data.len() != self.bytes {
            return false;
        }
        let mut digest = [0; 32];
        // SAFETY: Windows 10+ SHA-256 pseudo-handle, no key, bounded input,
        // and a writable buffer of exactly the SHA-256 output size.
        let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut digest) };
        let mut hex = String::with_capacity(64);
        status.is_ok()
            && digest.iter().all(|byte| write!(hex, "{byte:02x}").is_ok())
            && hex == self.sha256
    }

    pub(super) fn load(&self, folder: &Path) -> Option<Model> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(folder.join(self.name))
            .ok()?;
        let info = file.metadata().ok()?;
        if !info.is_file()
            || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || info.len() != self.bytes as u64
        {
            return None;
        }
        let mut data = Vec::new();
        data.try_reserve_exact(self.bytes).ok()?;
        data.resize(self.bytes, 0);
        file.read_exact(&mut data).ok()?;
        if !self.accepts(&data) {
            return None;
        }
        // Pack constant matrices once in the worker, not once per batch.
        ModelOptions::with_all_ops()
            .prepack_weights(true)
            .load(data)
            .ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_bytes_are_accepted() {
        let file = Weights {
            name: "sample",
            bytes: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        };
        assert!(file.accepts(b"abc"));
        for changed in [b"ab".as_slice(), b"abcd", b"abd", b""] {
            assert!(!file.accepts(changed));
        }
    }
}
