//! Private copies for Share and read-only access for the player. Only the completed
//! snapshot ever leaves this module. Work here belongs on a worker thread.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    FILE_SHARE_READ, FILE_TYPE_DISK, GetDriveTypeW, GetFileType, SECURITY_ANONYMOUS,
};
use windows::Win32::System::WindowsProgramming::{
    DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOTE, DRIVE_REMOVABLE,
};
use windows::core::PCWSTR;

use crate::open_with::{Media, media};

/// Shared with trim and GIF export to protect handoff and cleanup.
pub mod identity;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Root {
    Drive(u8),
    Share,
}

fn plain_name(name: &str) -> bool {
    if name.ends_with([' ', '.']) || name.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c)) {
        return false;
    }
    let base = name.split('.').next().unwrap_or_default().trim_end();
    !name.is_empty() && !is_dos_device_name(base)
}

/// Checks a file's base name after the caller has stripped its extension and trailing spaces.
pub fn is_dos_device_name(name: &str) -> bool {
    if name.eq_ignore_ascii_case("CON")
        || name.eq_ignore_ascii_case("PRN")
        || name.eq_ignore_ascii_case("AUX")
        || name.eq_ignore_ascii_case("NUL")
        || name.eq_ignore_ascii_case("CONIN$")
        || name.eq_ignore_ascii_case("CONOUT$")
    {
        return true;
    }
    let Some((port, number)) = name.split_at_checked(3) else {
        return false;
    };
    (port.eq_ignore_ascii_case("COM") || port.eq_ignore_ascii_case("LPT"))
        && (matches!(number.as_bytes(), [b'1'..=b'9']) || matches!(number, "¹" | "²" | "³"))
}

/// Keep a single file name, never a path. Allow for the numbered copy and
/// a terminating NUL for recipients that still use a MAX_PATH buffer.
fn transfer_name(folder: &Path, name: &str, extension: &str) -> Option<String> {
    if !plain_name(name) {
        return None;
    }
    let file = Path::new(name);
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| e.eq_ignore_ascii_case(extension))
        .unwrap_or(extension);
    let stem = file.file_stem()?.to_str()?;
    let room = 259usize.saturating_sub(folder.as_os_str().encode_wide().count() + 1);
    // Long-form directories can already exceed MAX_PATH. The volume's
    // component limit still applies, even to a verbatim path.
    let suffix = " (128).".len() + ext.len();
    let mut left = if room < suffix + 2 {
        255
    } else {
        room.min(255)
    } - suffix;
    let end = stem
        .char_indices()
        .find_map(|(i, c)| {
            if c.len_utf16() > left {
                return Some(i);
            }
            left -= c.len_utf16();
            None
        })
        .unwrap_or(stem.len());
    let stem = &stem[..end];
    let leaf = format!("{stem}.{ext}");
    (!stem.is_empty() && plain_name(&leaf)).then_some(leaf)
}

/// A source's base name for PNG file copies, drags and Share. Invalid
/// names use the caller's ordinary timestamped screenshot name instead.
pub fn picture_name(folder: &Path, name: &str) -> Option<String> {
    transfer_name(folder, name, "png")
}

fn document_root(path: &Path) -> Option<Root> {
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else {
        return None;
    };
    let root = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Root::Drive(letter),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            for part in [server.to_str()?, share.to_str()?] {
                if part.is_empty()
                    || part.ends_with([' ', '.'])
                    || part.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c))
                {
                    return None;
                }
            }
            if share.eq_ignore_ascii_case("pipe")
                || share.eq_ignore_ascii_case("mailslot")
                || share.eq_ignore_ascii_case("IPC$")
            {
                return None;
            }
            Root::Share
        }
        _ => return None,
    };
    if parts.next()? != Component::RootDir || path.file_name().is_none() {
        return None;
    }
    for component in parts {
        let Component::Normal(name) = component else {
            return None;
        };
        let name = name.to_str()?;
        if !plain_name(name) {
            return None;
        }
    }
    Some(root)
}

/// Only ordinary file paths from an explicit user choice. Drive queries
/// and file access belong on a worker, never the launching UI thread.
pub fn document_path(path: &Path) -> bool {
    document_root(path).is_some_and(|root| {
        let Root::Drive(letter) = root else {
            return true;
        };
        let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
        matches!(
            // SAFETY: root is a NUL-terminated drive root, live for the call.
            unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) },
            DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK | DRIVE_REMOTE
        )
    })
}

fn opening_error(e: &io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(32 | 33) => "Another app is using the video. Close it and try again",
        Some(2 | 3 | 15 | 21 | 1167) => "Can’t find the video. Check the drive is connected",
        Some(53 | 54 | 59 | 64 | 67 | 121 | 1201 | 1222 | 1231 | 1232 | 2250) => {
            "Can’t reach the video. Check your network connection"
        }
        Some(206) => "The video path is too long. Try a shorter name or folder",
        Some(5) => "Couldn’t open the video. Check you have permission to read it",
        _ => "Can’t read the video. Check the drive or network connection",
    }
}

/// Held by the external clip window and its export jobs. Even an alias of
/// this file cannot be overwritten, remuxed, renamed or deleted while open.
pub struct ExternalClip(File);

impl ExternalClip {
    /// On the helper's worker. Validate again even when Core supplied the path.
    /// Check for a closed window before disk access and between MP4 boxes.
    pub fn open_unless(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<Self, &'static str> {
        if cancelled() {
            return Err("Opening cancelled");
        }
        if media(path) != Some(Media::Clip) || !document_path(path) {
            return Err("Choose an MP4 and check the drive is connected");
        }
        let mut file = read_locked(path, 0).map_err(|e| opening_error(&e))?;
        validate(&mut file, cancelled).map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
                "This video is damaged or hasn’t finished saving"
            }
            _ => "Can’t read the video. Check the drive is connected",
        })?;
        Ok(Self(file))
    }

    /// The player can distinguish a device loss from a codec error.
    pub fn playback_error(&self) -> &'static str {
        if self.0.metadata().is_err() {
            "Can’t read the video. Check the drive is connected"
        } else {
            "Windows can’t play this video. Try another MP4"
        }
    }
}

// Read box headers only, including 64-bit lengths. Check for the movie
// metadata and media data in either order. The player checks the codecs.
fn validate(input: &mut File, cancelled: &dyn Fn() -> bool) -> io::Result<u64> {
    let size = input.metadata()?.len();
    let mut at = 0u64;
    let mut movie = false;
    let mut data = false;
    for _ in 0..100_000 {
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if at == size {
            break;
        }
        input.seek(SeekFrom::Start(at))?;
        let mut length = [0; 4];
        let mut kind = [0; 4];
        input.read_exact(&mut length)?;
        input.read_exact(&mut kind)?;
        if at == 0 && kind != *b"ftyp" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let (len, header) = match u32::from_be_bytes(length) {
            0 => (size - at, 8),
            1 => {
                let mut wide = [0; 8];
                input.read_exact(&mut wide)?;
                (u64::from_be_bytes(wide), 16)
            }
            n => (u64::from(n), 8),
        };
        if len < header || len > size - at {
            return Err(io::ErrorKind::InvalidData.into());
        }
        movie |= kind == *b"moov" && len > header;
        data |= kind == *b"mdat" && len > header;
        at += len;
    }
    if at != size || !movie || !data {
        return Err(io::ErrorKind::InvalidData.into());
    }
    input.rewind()?;
    Ok(size)
}

/// A file in Facet's existing temporary recordings folder. A cancelled
/// preparation deletes its file. After delivery the ordinary sweep owns it.
pub struct Snapshot {
    path: PathBuf,
    reader: Option<File>,
    original: File,
    delivered: bool,
}

impl Snapshot {
    /// A new PNG. The caller supplies only the flattened save result.
    pub fn picture(folder: &Path, name: &str, png: &[u8]) -> io::Result<Self> {
        if !png.starts_with(b"\x89PNG\r\n\x1a\n") || !png.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Self::write(folder, name, "png", |out| out.write_all(png))
    }

    /// Take a stable copy after successful finalisation. Holding the source
    /// read-only denies concurrent writes and renames for the entire copy.
    pub fn clip(folder: &Path, source: &Path, cancelled: &dyn Fn() -> bool) -> io::Result<Self> {
        if media(source) != Some(Media::Clip) || !document_path(source) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut input = read_locked(source, 0)?;
        let size = validate(&mut input, cancelled)?;
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let name = source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(io::ErrorKind::InvalidInput)?;
        Self::write(folder, name, "mp4", |out| {
            let mut buffer = vec![0; 256 * 1024];
            let mut left = size;
            while left != 0 {
                if cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let n = left.min(buffer.len() as u64) as usize;
                input.read_exact(&mut buffer[..n])?;
                out.write_all(&buffer[..n])?;
                left -= n as u64;
            }
            Ok(())
        })
    }

    fn write(
        folder: &Path,
        name: &str,
        extension: &str,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<Self> {
        use windows::Win32::Storage::FileSystem::{
            DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES,
        };
        let name = transfer_name(folder, name, extension).ok_or(io::ErrorKind::InvalidInput)?;
        let (stem, ext) = name.rsplit_once('.').ok_or(io::ErrorKind::InvalidInput)?;
        std::fs::create_dir_all(folder)?;
        for number in 1..=128 {
            let path = if number == 1 {
                folder.join(&name)
            } else {
                folder.join(format!("{stem} ({number}).{ext}"))
            };
            let output = OpenOptions::new()
                .create_new(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .write(true)
                .access_mode(FILE_GENERIC_WRITE.0 | DELETE.0)
                .security_qos_flags(SECURITY_ANONYMOUS.0)
                .share_mode(0)
                .open(&path);
            let mut out = match output {
                Ok(file) => file,
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        || (e.kind() == io::ErrorKind::PermissionDenied
                            && path.symlink_metadata().is_ok()) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            };
            // Without it the file only outlives its day: the sweep leaves it.
            let _ = identity::sign(&out);
            // An attributes-only handle can coexist with the exclusive writer.
            // Keep it through the switch to a read lock and through cancellation.
            let original = File::options()
                .access_mode(FILE_READ_ATTRIBUTES.0)
                .security_qos_flags(SECURITY_ANONYMOUS.0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&path)
                .and_then(|file| {
                    if !identity::same_file(&file, &out)? {
                        return Err(io::Error::other("the share file has changed"));
                    }
                    Ok(file)
                });
            let original = match original {
                Ok(file) => file,
                Err(error) => {
                    let _ = identity::remove(&out);
                    return Err(error);
                }
            };
            let mut copy = Self {
                path,
                reader: None,
                original,
                delivered: false,
            };
            let result = write(&mut out).and_then(|()| out.sync_all());
            drop(out);
            result?;
            copy.reader = Some(identity::pin(&copy.original, &copy.path)?);
            return Ok(copy);
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// Only available after the writer closed and the read lock was acquired.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The receiver may still need the path after our window or process
    /// closes. Keep it until the existing age and open-handle checks pass.
    pub fn delivered(&mut self) {
        self.delivered = true;
    }
}

fn read_locked(path: &Path, flags: u32) -> io::Result<File> {
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(flags)
        .security_qos_flags(SECURITY_ANONYMOUS.0)
        .open(path)?;
    // SAFETY: file owns the handle throughout the type query.
    if unsafe { GetFileType(HANDLE(file.as_raw_handle())) } != FILE_TYPE_DISK {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if !self.delivered {
            drop(self.reader.take());
            let _ = identity::remove_copy(&self.original, &self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_names_are_single_components_with_room_for_a_number() {
        let folder = Path::new(r"D:\Temporary recordings");
        for bad in [
            "",
            ".",
            "..",
            "aux.jpg",
            "COM¹.png",
            "nul .foo.jpg",
            "c:foo",
            r"dir\out.png",
            "../bad",
            "out.png:stream",
            "a?",
            "a\0b",
            "b.",
        ] {
            assert_eq!(picture_name(folder, bad), None);
        }
        assert_eq!(
            picture_name(folder, "A.v2.PNG").as_deref(),
            Some("A.v2.PNG")
        );
        assert_eq!(
            picture_name(folder, "A..v2..png").as_deref(),
            Some("A..v2..png")
        );
        for n in 1..=270 {
            let stem = "🍎a".repeat(n);
            let name = picture_name(folder, &format!("{stem}.jpeg")).unwrap();
            let kept = name.strip_suffix(".png").unwrap();
            assert!(stem.starts_with(kept));
            assert!(
                folder
                    .join(format!("{kept} (128).png"))
                    .as_os_str()
                    .encode_wide()
                    .count()
                    < 260
            );
            assert_eq!(picture_name(folder, &name), Some(name));
        }
    }

    #[test]
    fn simultaneous_png_shares_skip_existing_files_and_folders() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("share-pair-{}", std::process::id()));
        let name = "Screenshot 2026-12-30 191500.png";
        let occupied = dir.join("Screenshot 2026-12-30 191500 (2).png");
        std::fs::create_dir_all(&occupied)?;
        File::create_new(dir.join(name))?.write_all(b"mine")?;
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\0IEND\xaeB\x60\x82";
        let pair = std::thread::scope(|s| {
            let one = s.spawn(|| Snapshot::picture(&dir, name, png));
            let two = Snapshot::picture(&dir, name, png);
            [one.join().unwrap().unwrap(), two.unwrap()]
        });
        let mut paths = pair.each_ref().map(|copy| copy.path());
        paths.sort();
        assert_eq!(
            paths,
            [
                dir.join("Screenshot 2026-12-30 191500 (3).png"),
                dir.join("Screenshot 2026-12-30 191500 (4).png")
            ]
        );
        drop(pair);
        assert_eq!(std::fs::read(dir.join(name))?, b"mine");
        std::fs::remove_file(dir.join(name))?;
        std::fs::remove_dir(occupied)?;
        std::fs::remove_dir(dir)
    }

    #[test]
    fn cancelled_share_never_removes_a_replacement() -> io::Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("share-replaced-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let mut copy = Snapshot::write(&dir, "Screenshot", "png", |out| out.write_all(b"mine"))?;
        let path = copy.path().to_owned();
        let other = dir.join("moved.png");
        // Interleave with cancellation just after it releases the read lock.
        drop(copy.reader.take());
        std::fs::rename(&path, &other)?;
        std::fs::write(&path, b"later")?;
        drop(copy);
        let kept = std::fs::read(&path).ok();
        assert_eq!(std::fs::read(&other)?, b"mine");
        if kept.is_some() {
            std::fs::remove_file(path)?;
        }
        std::fs::remove_file(other)?;
        std::fs::remove_dir(dir)?;
        assert_eq!(kept.as_deref(), Some(b"later".as_slice()));
        Ok(())
    }

    #[test]
    fn windows_review_cancel_before_opening_and_report_long_paths() {
        let result = Snapshot::clip(
            Path::new("unused"),
            Path::new(r"D:\missing\clip.mp4"),
            &|| true,
        );
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::Interrupted);
        assert!(opening_error(&io::Error::from_raw_os_error(206)).contains("shorter"));
    }

    #[test]
    fn only_drive_or_share_paths_and_plain_files() {
        for name in [
            r"\\example\films\my clip.mp4",
            r"\\?\UNC\example\films\ö.mp4",
        ] {
            assert_eq!(document_root(Path::new(name)), Some(Root::Share));
        }
        for code in [53, 64, 67, 1231] {
            assert!(opening_error(&io::Error::from_raw_os_error(code)).contains("network"));
        }
        for code in [2, 21, 1167] {
            assert!(opening_error(&io::Error::from_raw_os_error(code)).contains("drive"));
        }
        for name in [
            r"\\example\pipe\a.mp4",
            r"\\?\UNC\example\IPC$\a.png",
            r"C:a.png",
            r"D:\a\..\b.jpg",
            r"D:\a.png:stream.mp4",
            r"D:\NUL.mp4",
            r"\\.\pipe\x.png",
            r"\\?\D:\COM¹.mp4",
            r"D:\x\LPT2 .png",
            r"D:\a\foo. \x.jpg",
        ] {
            assert_eq!(document_root(Path::new(name)), None);
        }
        for name in [r"D:\folder\cat 🐈.jpg", r"\\?\D:\folder\ö.mp4"] {
            assert_eq!(document_root(Path::new(name)), Some(Root::Drive(b'D')));
        }
    }

    #[test]
    fn failed_and_cancelled_writes_go_and_delivery_leaves_a_locked_file() -> io::Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("transfer-{}", std::process::id()));
        assert!(
            Snapshot::write(&dir, "Test", "png", |out| {
                out.write_all(b"partial")?;
                Err(io::ErrorKind::WriteZero.into())
            })
            .is_err()
        );
        assert_eq!(std::fs::read_dir(&dir)?.count(), 0);
        let dir = dir.canonicalize()?;
        let source = dir.join("测试 1.mp4");
        let clip = b"\0\0\0\x10ftypisom1234\0\0\0\x0cmoov1234\0\0\0\x0cmdat5678";
        for end in 0..clip.len() {
            std::fs::write(&source, &clip[..end])?;
            assert!(Snapshot::clip(&dir, &source, &|| false).is_err());
            assert!(ExternalClip::open_unless(&source, &|| false).is_err());
        }
        std::fs::write(&source, clip)?;
        let writer = File::options().write(true).open(&source)?;
        assert!(Snapshot::clip(&dir, &source, &|| false).is_err());
        assert!(
            matches!(ExternalClip::open_unless(&source, &|| false), Err(line) if line.contains("Another app"))
        );
        drop(writer);
        let lock = ExternalClip::open_unless(&source, &|| false).map_err(io::Error::other)?;
        assert!(File::options().write(true).open(&source).is_err());
        assert!(std::fs::rename(&source, dir.join("other.mp4")).is_err());
        assert!(std::fs::remove_file(&source).is_err());
        assert!(lock.playback_error().contains("Windows"));
        assert_eq!(std::fs::read(&source)?, clip);
        assert_eq!(std::fs::read_dir(&dir)?.count(), 1);
        drop(lock);
        assert!(Snapshot::clip(&dir, &source, &|| true).is_err());
        assert_eq!(std::fs::read_dir(&dir)?.count(), 1);
        let copy = Snapshot::clip(&dir, &source, &|| false)?;
        let first = copy.path().to_owned();
        assert_eq!(first.file_name().unwrap(), "测试 1 (2).mp4");
        assert_eq!(std::fs::read(&first)?, std::fs::read(&source)?);
        assert!(File::options().write(true).open(&first).is_err());
        drop(copy);
        assert!(!first.exists());
        let mut copy = Snapshot::clip(&dir, &source, &|| false)?;
        let path = copy.path().to_owned();
        copy.delivered();
        drop(copy);
        assert!(path.exists());
        std::fs::remove_file(path)?;
        std::fs::remove_file(source)?;
        std::fs::remove_dir(dir)
    }
}
