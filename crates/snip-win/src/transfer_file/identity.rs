//! File identity and removal by handle. A queued cleanup must never delete
//! a later file that has taken the same name.
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_DISPOSITION_INFO, FileDispositionInfo,
    GetFileInformationByHandle, SetFileInformationByHandle,
};

/// Read the volume, file index and link metadata from an open file.
pub fn information(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: a live file handle and a writable record of the required size.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
        .map_err(io::Error::other)?;
    Ok(info)
}

/// Request removal on close through the handle whose identity we checked.
pub fn remove(file: &File) -> io::Result<()> {
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the live file handle and a buffer of the size and type
    // required by FileDispositionInfo.
    unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(io::Error::other)
}

/// Keep the copy open from before it is moved to the public name.
/// A rename is allowed. A concurrent rewrite must wait for the owner.
pub fn hold(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    };
    File::options()
        .read(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .security_qos_flags(super::SECURITY_ANONYMOUS.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
}

/// Open an attributes-only handle to the file `created` at `path` and verify
/// both handles refer to the same file. Keeping this handle pins the file's
/// identity for later cleanup without blocking readers, writers, renames or
/// deletions.
pub fn track(created: &File, path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    let original = File::options()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .security_qos_flags(super::SECURITY_ANONYMOUS.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    if !same_file(&original, created)? {
        return Err(io::Error::other("the created file has changed"));
    }
    Ok(original)
}

/// Take the public name out of circulation before passing it to another
/// worker. The staging handle allows the rename into place. It alone
/// cannot stop a later rename, so match the new handle while both live.
pub fn pin(original: &File, path: &Path) -> io::Result<File> {
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let current = super::read_locked(path, FILE_FLAG_OPEN_REPARSE_POINT.0)?;
    let info = information(&current)?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || !same_identity(&information(original)?, &info)
    {
        return Err(io::Error::other("the saved copy has changed"));
    }
    Ok(current)
}

/// Compare the volume and file index while both handles are alive.
pub fn same_file(a: &File, b: &File) -> io::Result<bool> {
    Ok(same_identity(&information(a)?, &information(b)?))
}

fn same_identity(a: &BY_HANDLE_FILE_INFORMATION, b: &BY_HANDLE_FILE_INFORMATION) -> bool {
    a.dwVolumeSerialNumber == b.dwVolumeSerialNumber
        && a.nFileIndexHigh == b.nFileIndexHigh
        && a.nFileIndexLow == b.nFileIndexLow
}

/// Reopen by name without sharing deletion, then delete by that handle
/// only if the file is still the one the worker kept open.
pub fn remove_copy(original: &File, path: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    };
    let current = File::options()
        .access_mode(DELETE.0)
        .share_mode(FILE_SHARE_READ.0)
        .security_qos_flags(super::SECURITY_ANONYMOUS.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let a = information(original)?;
    let b = information(&current)?;
    if b.nNumberOfLinks == 1
        && b.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
        && same_identity(&a, &b)
    {
        remove(&current)?;
    }
    Ok(())
}
