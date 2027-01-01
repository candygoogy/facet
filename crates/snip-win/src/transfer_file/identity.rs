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
pub(crate) fn information(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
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

/// Sign a file Facet just created in its temporary folder, where a name such
/// as Design.png does not tell whose it is. The signature is the fraction of
/// a second in the creation time, worked out from the file's own index. It
/// takes no second file or stream, and a paste elsewhere does not carry it.
pub fn sign(file: &File) -> io::Result<()> {
    use std::os::windows::fs::{FileTimesExt, MetadataExt};
    let meta = file.metadata()?;
    let second = meta.created()?
        - std::time::Duration::from_nanos(meta.creation_time() % TICKS_PER_SECOND * 100);
    let signed = second + std::time::Duration::from_nanos(signature(&information(file)?) * 100);
    file.set_times(std::fs::FileTimes::new().set_created(signed))
}

/// Whether [`sign`] signed this very file. A file that took its name later
/// has another index, even where Windows gives it the old creation time.
pub fn signed(file: &File) -> io::Result<bool> {
    use std::os::windows::fs::MetadataExt;
    let created = file.metadata()?.creation_time();
    Ok(created % TICKS_PER_SECOND == signature(&information(file)?))
}

/// File times count steps of 100 ns.
const TICKS_PER_SECOND: u64 = 10_000_000;

/// Never 0, which a file system with coarser times gives every file. Files
/// signed by an earlier version rely on this, so it must stay the same.
fn signature(info: &BY_HANDLE_FILE_INFORMATION) -> u64 {
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    let mut x = index ^ (u64::from(info.dwVolumeSerialNumber) << 16) ^ 0x4661_6365_7421_0901;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (x ^ (x >> 31)) % (TICKS_PER_SECOND - 1) + 1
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
