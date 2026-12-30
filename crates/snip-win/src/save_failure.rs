//! Why an automatic save failed, in the four kinds Snipping Tool tells apart:
//! the corner card and the Windows notification say each in its own words.

use std::io;

/// Why an automatic save failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveFailure {
    /// The folder is not there and could not be made (its drive or share is gone, or no
    /// Screenshots folder is known).
    FolderMissing,
    /// Windows refused access to the folder or the file.
    NoPermission,
    /// The disk is full.
    DiskFull,
    /// Another file already exists under the chosen name.
    AlreadyExists,
    /// Anything else (the picture could not be encoded, the saving thread is gone...).
    Other,
}

impl SaveFailure {
    /// The kind of the file error `e`. Pure. The standard library sorts Windows' codes:
    /// path, file, drive or share not found are `NotFound`; `ERROR_ACCESS_DENIED` is
    /// `PermissionDenied`; `ERROR_DISK_FULL` and `ERROR_HANDLE_DISK_FULL` are `StorageFull`;
    /// `ERROR_ALREADY_EXISTS` and `ERROR_FILE_EXISTS` are `AlreadyExists`.
    pub fn of(e: &io::Error) -> SaveFailure {
        match e.kind() {
            io::ErrorKind::NotFound => SaveFailure::FolderMissing,
            io::ErrorKind::PermissionDenied => SaveFailure::NoPermission,
            io::ErrorKind::StorageFull => SaveFailure::DiskFull,
            io::ErrorKind::AlreadyExists => SaveFailure::AlreadyExists,
            _ => SaveFailure::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_DISK_FULL, ERROR_FILE_EXISTS,
        ERROR_FILE_NOT_FOUND, ERROR_HANDLE_DISK_FULL, ERROR_INVALID_DRIVE, ERROR_PATH_NOT_FOUND,
        ERROR_SHARING_VIOLATION, WIN32_ERROR,
    };

    fn os(code: WIN32_ERROR) -> io::Error {
        io::Error::from_raw_os_error(code.0 as i32)
    }

    #[test]
    fn each_windows_error_gives_its_kind() {
        for (code, kind) in [
            (ERROR_PATH_NOT_FOUND, SaveFailure::FolderMissing),
            (ERROR_FILE_NOT_FOUND, SaveFailure::FolderMissing),
            (ERROR_INVALID_DRIVE, SaveFailure::FolderMissing),
            (ERROR_ACCESS_DENIED, SaveFailure::NoPermission),
            (ERROR_DISK_FULL, SaveFailure::DiskFull),
            (ERROR_HANDLE_DISK_FULL, SaveFailure::DiskFull),
            (ERROR_ALREADY_EXISTS, SaveFailure::AlreadyExists),
            (ERROR_FILE_EXISTS, SaveFailure::AlreadyExists),
            (ERROR_SHARING_VIOLATION, SaveFailure::Other),
        ] {
            assert_eq!(SaveFailure::of(&os(code)), kind, "error {}", code.0);
        }
        assert_eq!(
            SaveFailure::of(&io::Error::other("encoding failed")),
            SaveFailure::Other
        );
    }
}
