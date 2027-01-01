//! Moving files without overwriting an existing destination, including on long paths.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MOVEFILE_WRITE_THROUGH, MoveFileExW};

/// Moves a file without replacing an existing destination.
///
/// # Errors
/// Returns the Windows move error, including `AlreadyExists` if the destination exists.
pub fn move_new(from: &Path, to: &Path, write_through: bool) -> std::io::Result<()> {
    let flags = if write_through {
        MOVEFILE_WRITE_THROUGH
    } else {
        MOVE_FILE_FLAGS(0)
    };
    let from = windows::core::HSTRING::from(long_form(from).as_os_str());
    let to = windows::core::HSTRING::from(long_form(to).as_os_str());
    // SAFETY: both strings are NUL-terminated and live through the call. Without
    // MOVEFILE_REPLACE_EXISTING the move fails when `to` exists.
    unsafe { MoveFileExW(&from, &to, flags) }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xffff))
}

/// Uses an extended-length path near `MAX_PATH` for calls such as `MoveFileExW`.
pub fn long_form(path: &Path) -> PathBuf {
    /// Below `MAX_PATH` with room for a name's own number.
    const SHORT: usize = 240;
    if path.as_os_str().len() < SHORT {
        return path.to_path_buf();
    }
    match (path.parent().map(std::fs::canonicalize), path.file_name()) {
        (Some(Ok(folder)), Some(name)) => folder.join(name),
        _ => path.to_path_buf(),
    }
}
