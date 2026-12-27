//! Both the passive status reader and the writer pin the same local path.
//! No worker lock, creation or writes on a passive read.

use crate::Failure::{self, *};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf, Prefix},
};
use windows::{
    Win32::{Foundation::HANDLE, Storage::FileSystem::*},
    core::HSTRING,
};

fn fixed_drive(dir: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = dir.components().next() else {
        return false;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return false;
    };
    if !dir.is_absolute() {
        return false;
    }
    // A drive letter alone might be a mapped share or a SUBST to a
    // redirected folder. Query the DOS namespace before touching the drive.
    let drive = format!("{}:", char::from(letter));
    let mut device = [0; 1024];
    // SAFETY: NUL-terminated drive name and writable output of the given length.
    let count = unsafe { QueryDosDeviceW(&HSTRING::from(&drive), Some(&mut device)) };
    if count == 0 {
        return false;
    }
    let Some(end) = device.iter().position(|&n| n == 0) else {
        return false;
    };
    let path = String::from_utf16_lossy(&device[..end]);
    let local = path
        .strip_prefix(r"\Device\HarddiskVolume")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
    // SAFETY: absolute NUL-terminated root. DRIVE_FIXED = 3.
    local && unsafe { GetDriveTypeW(&HSTRING::from(format!("{drive}\\"))) } == 3
}

pub fn pin(dir: &Path, create: bool) -> Result<Vec<File>, Failure> {
    if !fixed_drive(dir) {
        return Err(Disk);
    }
    let mut locks = Vec::new();
    let mut path = PathBuf::new();
    for part in dir.components() {
        path.push(part);
        match part {
            Component::Prefix(_) | Component::RootDir => continue,
            Component::Normal(_) => {}
            _ => return Err(Disk),
        }
        let open = || {
            OpenOptions::new()
                .access_mode(FILE_LIST_DIRECTORY.0)
                .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&path)
        };
        let handle = match open() {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                match fs::create_dir(&path) {
                    Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(Disk),
                    _ => {}
                }
                open()
            }
            result => result,
        }
        .map_err(|_| Disk)?;
        validate(&handle, true)?;
        locks.push(handle);
    }
    Ok(locks)
}

pub fn validate(file: &File, directory: bool) -> Result<(), Failure> {
    let meta = file.metadata().map_err(|_| Disk)?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || meta.is_dir() != directory
        || (!directory && !meta.is_file())
    {
        return Err(Disk);
    }
    if !directory {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: live file handle and an output record of the expected size.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(|_| Disk)?;
        if info.nNumberOfLinks != 1 {
            return Err(Disk);
        }
    }
    Ok(())
}

pub fn read(path: &Path, limit: u64) -> Result<(File, Vec<u8>), Failure> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(32) {
                Busy
            } else {
                Disk
            }
        })?;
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

pub fn lock(dir: &Path, create: bool) -> Result<File, Failure> {
    let guard = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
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
    Ok(guard)
}

pub fn remove(path: &Path) -> Result<(), Failure> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(Disk),
    }
}

/// The caller owns update.lock. Never truncate an existing path, including
/// a planted hard link. No unverified download can replace the last package.
pub fn store(dir: &Path, name: &str, data: &[u8], full: bool) -> Result<(), Failure> {
    let temp = dir.join(if name == "state.json" {
        "state.tmp"
    } else {
        "pending"
    });
    remove(&temp)?;
    let write = || -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&temp)?;
        if full {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        if name != "pending" {
            fs::rename(&temp, dir.join(name))?;
        }
        Ok(())
    };
    write().map_err(|_| {
        let _ = remove(&temp);
        Disk
    })
}
