//! Writing a picture to a file, and the Save as dialog.

use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use snip_geometry::Bitmap;
use snip_settings::ImageFormat;
use snip_win::SaveFailure;
use windows::Win32::Foundation::HWND;
use windows::Win32::Globalization::{
    CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoTaskMemFree,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FileSaveDialog, IFileSaveDialog, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::PCWSTR;

use crate::com::Com;
use crate::encode::{encode_jpg, encode_png};

mod rows;
pub use rows::EditedPicture;

// TODO: observe. Snipping Tool's JPEG quality is not known;
// 90 until a JPEG it saved is read.
/// JPEG quality of saved files.
const JPG_QUALITY: u8 = 90;

/// Which operation failed, without the file name or the encoder input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveStage {
    /// The saving worker was unavailable.
    Queue,
    /// An earlier picture could not be recovered.
    Decode,
    /// No bytes came back from the encoder.
    Encode,
    /// The destination is invalid or could not be created.
    Folder,
    /// Could not write the temporary file.
    Write,
    /// Could not replace the destination.
    Replace,
    /// A later request already wrote this file.
    Superseded,
}

/// What became of a save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    /// The file was written here.
    Saved(PathBuf),
    /// Nothing was written. The preview offers "Save elsewhere" and says `kind` in
    /// Snipping Tool's words. Keep the detailed reason out of logs.
    NeedsOtherFolder {
        /// What went wrong, in words.
        reason: String,
        /// Why, as the card tells it.
        kind: SaveFailure,
        /// Operation that failed.
        stage: SaveStage,
        /// System error code when available.
        code: Option<i32>,
    },
}

/// Saves `b` as `folder\name` in `format`, creating `folder` if it is missing.
///
/// `name` is the whole file name with its extension, picked with
/// [`unique_path`](crate::unique_path). An existing file is never replaced: should one
/// appear under the name meanwhile (another program saving in the same second, a sync
/// client, another PC on a shared folder), the next free number is taken, and
/// [`SaveOutcome::Saved`] gives the name used. Save as, which asked the user, replaces with
/// [`save_encoded_replacing`]. The file is written under a temporary name in the same
/// folder and moved to its name once complete, so a half-written picture never carries the
/// real name. Every failure (folder not creatable or not writable, disk full, encoding)
/// gives [`SaveOutcome::NeedsOtherFolder`] with its kind ([`SaveFailure::of`] for a file
/// error, `Other` for encoding), and no temporary file is left behind.
pub fn auto_save(b: &Bitmap, folder: &Path, name: &str, format: ImageFormat) -> SaveOutcome {
    save_encoded(&encode_for_file(b, format), folder, name, format)
}

/// The bytes [`auto_save`] writes for `b` in `format`: [`encode_png`], or JPEG at the
/// saved files' quality. Empty if `b` cannot be encoded.
pub fn encode_for_file(b: &Bitmap, format: ImageFormat) -> Vec<u8> {
    match format {
        ImageFormat::Png => encode_png(b),
        ImageFormat::Jpg => encode_jpg(b, JPG_QUALITY),
    }
}

/// [`auto_save`] of a picture already encoded by [`encode_for_file`] as `format`, so the
/// same bytes can serve elsewhere (a pin's PNG) without a second encode.
/// Never replaces a file ([`auto_save`]).
pub fn save_encoded(bytes: &[u8], folder: &Path, name: &str, format: ImageFormat) -> SaveOutcome {
    match save(Contents::Bytes(bytes), folder, name, format, None) {
        Ok(path) => SaveOutcome::Saved(path),
        Err(outcome) => outcome,
    }
}

/// [`save_encoded`] for Save as: the file the user chose is replaced (the dialog asked).
pub fn save_encoded_replacing(
    bytes: &[u8],
    folder: &Path,
    name: &str,
    format: ImageFormat,
) -> SaveOutcome {
    Replacement::new(folder.join(name)).write(bytes, format)
}

/// The last successful request per destination. Only overlapping requests
/// need to remember one another, including a request still decoding a pin.
type Placements = Mutex<Vec<Placement>>;

struct Placement {
    path: Vec<u16>,
    latest: Arc<Mutex<u64>>,
}

/// How [`Replacement::place`] publishes the finished temporary file.
#[derive(Clone, Copy)]
enum PlaceMode {
    Replace,
    New,
    After(u64),
}

/// A Save or Save as, ordered when requested, before work leaves the UI thread.
#[derive(Clone)]
pub struct Replacement {
    path: PathBuf,
    order: u64,
    placements: Arc<Placements>,
    mode: PlaceMode,
}

impl Replacement {
    /// Reserve an order without accessing the destination or waiting on file I/O.
    pub fn new(path: PathBuf) -> Self {
        Self::with_mode(path, PlaceMode::Replace)
    }

    /// Inspect right after a Save as dialog returns: an existing file was confirmed by
    /// the user and may be replaced; a free name must stay free until placed.
    pub fn checked(path: PathBuf) -> Self {
        let mode = if long_form(&path).try_exists().unwrap_or(false) {
            PlaceMode::Replace
        } else {
            PlaceMode::New
        };
        Self::with_mode(path, mode)
    }

    /// Follow-up Save to the same path while `self` is still in flight: replaces only
    /// when `self` may replace or has already placed its file.
    pub fn follow(&self) -> Self {
        let mode = match self.mode {
            PlaceMode::Replace => PlaceMode::Replace,
            PlaceMode::New => PlaceMode::After(self.order),
            PlaceMode::After(first) => PlaceMode::After(first),
        };
        Self::with_mode(self.path.clone(), mode)
    }

    /// The chosen output path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn with_mode(path: PathBuf, mode: PlaceMode) -> Self {
        static ACTIVE: Mutex<Weak<Placements>> = Mutex::new(Weak::new());
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut active = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
        let placements = active.upgrade().unwrap_or_else(|| {
            let placements = Arc::new(Placements::default());
            *active = Arc::downgrade(&placements);
            placements
        });
        Self {
            path,
            order: NEXT.fetch_add(1, Ordering::Relaxed),
            placements,
            mode,
        }
    }

    /// Write the encoded picture unless a newer save has already landed here.
    pub fn write(&self, bytes: &[u8], format: ImageFormat) -> SaveOutcome {
        self.place_encoded(Contents::Bytes(bytes), format)
    }

    fn place_encoded(&self, contents: Contents<'_>, format: ImageFormat) -> SaveOutcome {
        let (Some(folder), Some(name)) = (self.path.parent(), self.path.file_name()) else {
            return SaveOutcome::NeedsOtherFolder {
                reason: "not a file path".into(),
                stage: SaveStage::Folder,
                code: None,
                kind: SaveFailure::Other,
            };
        };
        match save(
            contents,
            folder,
            &name.to_string_lossy(),
            format,
            Some(self),
        ) {
            Ok(path) => SaveOutcome::Saved(path),
            Err(outcome) => outcome,
        }
    }

    /// Only saves still in flight need to agree on a destination. Compare
    /// the original UTF-16 names with the Windows ordinal case table. Unicode
    /// uppercasing can turn a single character into several (e.g. ß into SS),
    /// and lossy string conversion can turn different file names into one.
    fn destination(&self, folder: &Path) -> std::io::Result<Arc<Mutex<u64>>> {
        let folder = if folder.as_os_str().is_empty() {
            Path::new(".")
        } else {
            folder
        };
        let dir = std::fs::canonicalize(folder).or_else(|_| std::path::absolute(folder))?;
        let name = self
            .path
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let mut path: Vec<u16> = dir.join(name).as_os_str().encode_wide().collect();
        // Ordinary Windows paths discard trailing spaces and periods.
        // An explicit verbatim path can name a different file with either.
        if !matches!(
            self.path.components().next(),
            Some(std::path::Component::Prefix(prefix)) if prefix.kind().is_verbatim()
        ) {
            while matches!(path.last().copied(), Some(0x20 | 0x2e)) {
                path.pop();
            }
        }
        // CompareStringOrdinal takes signed 32-bit slice lengths.
        if path.len() > i32::MAX as usize {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let mut entries = self
            .placements
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for entry in entries.iter() {
            // SAFETY: both slices hold the complete names for the duration
            // of the call. Explicit lengths exclude the need for terminators.
            match unsafe { CompareStringOrdinal(&entry.path, &path, true) } {
                CSTR_EQUAL => return Ok(Arc::clone(&entry.latest)),
                CSTR_LESS_THAN | CSTR_GREATER_THAN => {}
                _ => return Err(std::io::Error::last_os_error()),
            }
        }
        let latest = Arc::new(Mutex::new(0));
        entries.push(Placement {
            path,
            latest: Arc::clone(&latest),
        });
        Ok(latest)
    }

    /// Resolve the directory on the worker, after creating the temporary there.
    /// Only the final rename holds the lock for this one destination.
    fn place(&self, temp: &Path, folder: &Path) -> std::io::Result<bool> {
        let destination = self.destination(folder)?;
        let mut latest = destination.lock().unwrap_or_else(PoisonError::into_inner);
        if *latest > self.order {
            return Ok(false);
        }
        let allow_replace = match self.mode {
            PlaceMode::Replace => true,
            PlaceMode::New => false,
            PlaceMode::After(first) => *latest >= first,
        };
        if allow_replace {
            std::fs::rename(temp, &self.path)?;
        } else {
            place_new_with(temp, &self.path, move_new)?;
        }
        *latest = self.order;
        Ok(true)
    }
}

enum Contents<'a> {
    Bytes(&'a [u8]),
    Png(crate::png_parallel::FilePng),
}

impl Contents<'_> {
    fn write(self, file: &mut std::fs::File) -> std::io::Result<()> {
        match self {
            Self::Bytes(bytes) => file.write_all(bytes),
            Self::Png(png) => {
                let mut out = std::io::BufWriter::with_capacity(1024 * 1024, file);
                png.write(&mut out)?;
                out.flush()
            }
        }
    }
}

/// Only the last step can find the chosen name taken. Before it, "already exists" is about
/// the folder (a file in its place) or a temporary name, which another name does not cure.
fn kind_at(stage: SaveStage, e: &std::io::Error) -> SaveFailure {
    match SaveFailure::of(e) {
        SaveFailure::AlreadyExists if stage != SaveStage::Replace => SaveFailure::Other,
        kind => kind,
    }
}

fn save(
    contents: Contents<'_>,
    folder: &Path,
    name: &str,
    format: ImageFormat,
    replace: Option<&Replacement>,
) -> Result<PathBuf, SaveOutcome> {
    std::fs::create_dir_all(folder).map_err(|e| {
        let reason = format!("cannot create the folder {}: {e}", folder.display());
        SaveOutcome::NeedsOtherFolder {
            kind: kind_at(SaveStage::Folder, &e),
            reason,
            stage: SaveStage::Folder,
            code: e.raw_os_error(),
        }
    })?;
    if matches!(contents, Contents::Bytes([])) {
        return Err(SaveOutcome::NeedsOtherFolder {
            kind: SaveFailure::Other,
            stage: SaveStage::Encode,
            code: None,
            reason: format!("the picture could not be encoded as {format:?}"),
        });
    }
    let target = folder.join(name);
    let failure = |stage, e: std::io::Error| SaveOutcome::NeedsOtherFolder {
        kind: kind_at(stage, &e),
        reason: format!("cannot write {}: {e}", target.display()),
        stage,
        code: e.raw_os_error(),
    };
    // Only a successful exclusive create gives us a file to clean up.
    let (temp, mut file) =
        create_temporary(folder, name).map_err(|e| failure(SaveStage::Write, e))?;
    let written = contents.write(&mut file).and_then(|()| file.sync_all());
    drop(file);
    let placed = written
        .map_err(|e| failure(SaveStage::Write, e))
        .and_then(|()| {
            if let Some(request) = replace {
                match request.place(&temp, folder) {
                    Ok(true) => Ok(request.path.clone()),
                    Ok(false) => {
                        return Err(SaveOutcome::NeedsOtherFolder {
                            kind: SaveFailure::Other,
                            reason: "a newer save already wrote this file".into(),
                            stage: SaveStage::Superseded,
                            code: None,
                        });
                    }
                    Err(e) => Err(e),
                }
            } else {
                move_to_free_name(&temp, folder, name)
            }
            .map_err(|e| failure(SaveStage::Replace, e))
        });
    if placed.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    placed
}

/// How many taken names a save passes over before it gives up.
const MAX_TRIES: usize = 1000;

/// Moves `temp` to `folder\name`, or, when a file has that name, to the next free numbered
/// name ([`unique_path`](crate::unique_path)), never over a file. The name it got.
fn move_to_free_name(temp: &Path, folder: &Path, name: &str) -> std::io::Result<PathBuf> {
    let mut tried: Vec<PathBuf> = Vec::new();
    loop {
        let to = crate::unique_path(folder, name, |p| {
            tried.iter().any(|t| t == p) || (!tried.is_empty() && p.exists())
        });
        match move_new(temp, &to) {
            Ok(()) => return Ok(to),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tried.len() < MAX_TRIES => {
                tried.push(to);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Renames `from` to `to` in the same folder, failing (`AlreadyExists`) rather than
/// replacing a file at `to`.
fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    let from = windows::core::HSTRING::from(long_form(from).as_os_str());
    let to = windows::core::HSTRING::from(long_form(to).as_os_str());
    // SAFETY: both strings are NUL-terminated and live through the call. Without
    // MOVEFILE_REPLACE_EXISTING the move fails when `to` exists.
    unsafe { MoveFileExW(&from, &to, MOVE_FILE_FLAGS(0)) }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xffff))
}

/// Moves `from` to `to` without replacing an existing file. On a network drive or file
/// system that reports the no-replace move unsupported, keeps `rename` when `to` is free.
fn place_new_with(
    from: &Path,
    to: &Path,
    move_fn: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    match move_fn(from, to) {
        Err(e) if move_new_unsupported(&e) => {
            if long_form(to).try_exists().unwrap_or(false) {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        other => other,
    }
}

fn move_new_unsupported(e: &std::io::Error) -> bool {
    use windows::Win32::Foundation::{
        ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED,
    };
    e.kind() == std::io::ErrorKind::Unsupported
        || matches!(
            e.raw_os_error(),
            Some(c)
                if c == ERROR_INVALID_FUNCTION.0 as i32
                    || c == ERROR_NOT_SUPPORTED.0 as i32
                    || c == ERROR_CALL_NOT_IMPLEMENTED.0 as i32
        )
}

/// `path` as Windows takes one longer than `MAX_PATH` (`\\?\...`), which the standard
/// library does by itself and a plain call does not; a short one as it is.
fn long_form(path: &Path) -> PathBuf {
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

/// A newly created temporary file whose identity is kept through an
/// attributes-only handle so failed hand-offs never remove a replacement.
pub struct UniqueFile {
    path: PathBuf,
    original: Option<std::fs::File>,
}

impl UniqueFile {
    /// The file's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file's path as a [`PathBuf`], for APIs taking `&[PathBuf]`.
    pub fn path_buf(&self) -> &PathBuf {
        &self.path
    }

    /// Removes the file if it is still the one created here. When identity
    /// could not be recorded, leaves the file for the daily sweep.
    pub fn remove(self) {
        let Self { path, original } = self;
        if let Some(original) = original {
            let _ = snip_win::transfer_file::identity::remove_copy(&original, &path);
            drop(original);
        }
    }

    #[cfg(test)]
    fn without_identity(path: PathBuf) -> Self {
        Self {
            path,
            original: None,
        }
    }
}

/// Writes `bytes` to a new file `folder\name`, or, when a file has that name, to the next
/// free numbered name, never over a file: for a file Facet makes for a moment (a pin
/// dragged out). The name it got.
pub fn write_unique(folder: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    write_unique_inner(folder, name, bytes, false).map(|file| file.path)
}

/// Like [`write_unique`], also keeping an attributes-only handle to the created file so
/// [`UniqueFile::remove`] deletes only the file created here without blocking receivers.
pub fn write_unique_tracked(
    folder: &Path,
    name: &str,
    bytes: &[u8],
) -> std::io::Result<UniqueFile> {
    write_unique_inner(folder, name, bytes, true)
}

fn write_unique_inner(
    folder: &Path,
    name: &str,
    bytes: &[u8],
    track: bool,
) -> std::io::Result<UniqueFile> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE, SECURITY_ANONYMOUS,
    };
    std::fs::create_dir_all(folder)?;
    let mut tried: Vec<PathBuf> = Vec::new();
    loop {
        let to = crate::unique_path(folder, name, |p| {
            tried.iter().any(|t| t == p) || p.symlink_metadata().is_ok()
        });
        let created = std::fs::OpenOptions::new()
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .access_mode(FILE_GENERIC_WRITE.0 | DELETE.0)
            .security_qos_flags(SECURITY_ANONYMOUS.0)
            .share_mode(0)
            .open(&to);
        match created {
            Ok(mut file) => {
                // The temporary folder's sweep takes a familiar name only with this.
                let _ = snip_win::transfer_file::identity::sign(&file);
                if let Err(e) = file.write_all(bytes) {
                    let _ = snip_win::transfer_file::identity::remove(&file);
                    return Err(e);
                }
                let original = track
                    .then(|| snip_win::transfer_file::identity::track(&file, &to).ok())
                    .flatten();
                drop(file);
                return Ok(UniqueFile { path: to, original });
            }
            Err(e)
                if (e.kind() == std::io::ErrorKind::AlreadyExists
                    || (e.kind() == std::io::ErrorKind::PermissionDenied
                        && to.symlink_metadata().is_ok()))
                    && tried.len() < MAX_TRIES =>
            {
                tried.push(to);
            }
            Err(e) => return Err(e),
        }
    }
}

/// A name in `folder` that no other save of this process uses at the same time.
///
/// Long file names (or names carrying a separator) fall back to a short temporary name so
/// saving near Windows' 260-character path limit does not fail on the temporary file when the
/// target path itself fits.
fn temporary_path(folder: &Path, name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    folder.join(temporary_name(Some(name), std::process::id(), n))
}

/// The name of process `pid`'s temporary number `n` for the file `name`: without it when it
/// is long or no plain name.
fn temporary_name(name: Option<&str>, pid: u32, n: u32) -> String {
    match name.filter(|name| name.len() <= 64 && !name.contains(['\\', '/'])) {
        Some(name) => format!("~{name}.{pid}-{n}.facet-tmp"),
        None => format!("~{pid}-{n}.facet-tmp"),
    }
}

/// The process whose temporary `file_name` is, when it is exactly the name
/// [`temporary_name`] gives a picture's, of a process id Windows can give (a multiple of
/// four, not 0).
fn temporary_owner(file_name: &str) -> Option<u32> {
    let stem = file_name.strip_prefix('~')?.strip_suffix(".facet-tmp")?;
    let (name, tail) = match stem.rsplit_once('.') {
        None => (None, stem),
        Some((name, tail)) => {
            format_of(Path::new(name))?;
            (Some(name), tail)
        }
    };
    let (pid, n) = tail.split_once('-')?;
    let (pid, n) = (pid.parse().ok()?, n.parse().ok()?);
    let possible = pid != 0 && pid % 4 == 0;
    (possible && temporary_name(name, pid, n) == file_name).then_some(pid)
}

/// How long a temporary has gone unwritten before it counts as left over. On a folder other
/// PCs use too, a process there may have the same id as one that ended here; a picture is
/// written within seconds.
const LEFTOVER_AGE: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Removes from `folder` the temporaries of saves whose process has ended (`ended` tells)
/// without finishing them, once they are [`LEFTOVER_AGE`] old. Returns how many went.
pub fn sweep_leftovers(folder: &Path, ended: &dyn Fn(u32) -> bool) -> usize {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return 0;
    };
    let leftover = |entry: &std::fs::DirEntry| {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(temporary_owner) else {
            return false;
        };
        // The entry's own data: a link counts as a link, not as what it points to.
        let old = entry.metadata().is_ok_and(|m| {
            m.is_file()
                && m.modified()
                    .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= LEFTOVER_AGE))
        });
        old && ended(pid)
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| leftover(e) && std::fs::remove_file(e.path()).is_ok())
        .count()
}

/// A crashed save or another PC on a share can have the same PID and counter.
fn create_temporary(folder: &Path, name: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    let mut tried = 0;
    loop {
        let path = temporary_path(folder, name);
        match std::fs::File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tried < MAX_TRIES => {
                tried += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Shows the Save as dialog over the window `owner` (0 for none) with `suggested` as the file
/// name, offering PNG (first) and JPEG. Blocks until the user closes it.
///
/// Returns the chosen path and the format its extension names (the chosen file type if the
/// extension names neither), or `None` if the user cancelled or the dialog could not open.
/// Call it on a UI thread: COM is set up there as single-threaded if it is not yet.
pub fn save_as_dialog(owner: isize, suggested: &str) -> Option<(PathBuf, ImageFormat)> {
    save_as_dialog_in(owner, suggested, None)
}

/// [`save_as_dialog`] opened in `folder` when there is one (the editor's open file's
/// folder); otherwise where the dialog opened last.
pub fn save_as_dialog_in(
    owner: isize,
    suggested: &str,
    folder: Option<&Path>,
) -> Option<(PathBuf, ImageFormat)> {
    let _com = Com::init(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
        .inspect_err(|e| dialog_error("init", e))
        .ok()?;
    let folder_name = folder.map(wide_path);
    let png_name = wide("PNG file");
    let png_spec = wide("*.png");
    let jpg_name = wide("JPEG file");
    let jpg_spec = wide("*.jpg;*.jpeg");
    let png_ext = wide("png");
    let file_name = wide(suggested);
    let types = [
        COMDLG_FILTERSPEC {
            pszName: PCWSTR(png_name.as_ptr()),
            pszSpec: PCWSTR(png_spec.as_ptr()),
        },
        COMDLG_FILTERSPEC {
            pszName: PCWSTR(jpg_name.as_ptr()),
            pszSpec: PCWSTR(jpg_spec.as_ptr()),
        },
    ];
    let parent = (owner != 0).then_some(HWND(owner as *mut core::ffi::c_void));
    // SAFETY: COM is initialised on this thread (`_com`). Every string is NUL-terminated and
    // outlives the dialog; `owner` is a window handle given by the caller, and a stale one
    // only makes `Show` fail.
    unsafe {
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)
            .inspect_err(|e| dialog_error("create", e))
            .ok()?;
        dialog
            .SetFileTypes(&types)
            .inspect_err(|e| dialog_error("configure", e))
            .ok()?;
        dialog
            .SetFileTypeIndex(1)
            .inspect_err(|e| dialog_error("configure", e))
            .ok()?;
        dialog
            .SetDefaultExtension(PCWSTR(png_ext.as_ptr()))
            .inspect_err(|e| dialog_error("configure", e))
            .ok()?;
        dialog
            .SetFileName(PCWSTR(file_name.as_ptr()))
            .inspect_err(|e| dialog_error("configure", e))
            .ok()?;
        // A folder that is gone or cannot be parsed only loses the suggestion.
        if let Some(name) = &folder_name
            && let Ok(item) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(name.as_ptr()), None)
        {
            let _ = dialog.SetFolder(&item);
        }
        let options = dialog
            .GetOptions()
            .inspect_err(|e| dialog_error("configure", e))
            .ok()?;
        dialog
            .SetOptions(options | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM)
            .inspect_err(|e| dialog_error("configure", e))
            .ok()?;
        // Cancelling gives an error too.
        if let Err(e) = dialog.Show(parent) {
            if cancelled(e.code()) {
                tracing::info!("save dialog cancelled");
            } else {
                dialog_error("show", &e);
            }
            return None;
        }
        let item = dialog
            .GetResult()
            .inspect_err(|e| dialog_error("result", e))
            .ok()?;
        let raw = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .inspect_err(|e| dialog_error("path", e))
            .ok()?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0.cast_const().cast()));
        let path = PathBuf::from(
            path.inspect_err(|_| tracing::warn!(stage = "name", "save dialog failed"))
                .ok()?,
        );
        let by_type = match dialog.GetFileTypeIndex() {
            Ok(2) => ImageFormat::Jpg,
            _ => ImageFormat::Png,
        };
        let format = format_of(&path).unwrap_or(by_type);
        Some((path, format))
    }
}

fn cancelled(code: windows::core::HRESULT) -> bool {
    code == windows::Win32::Foundation::ERROR_CANCELLED.to_hresult()
}

fn dialog_error(stage: &'static str, error: &windows::core::Error) {
    tracing::warn!(stage, code = error.code().0, "save dialog failed");
}

const MP4: (&str, &str, &str) = ("MP4 video", "*.mp4", "mp4");

/// The Save as dialog for a video: one file type, "MP4 video" (`*.mp4`), opened in `folder`.
/// Returns the chosen path, or `None` if the user cancelled or the dialog could not open.
/// Call it on a UI thread, as [`save_as_dialog`].
pub fn save_video_dialog(owner: isize, suggested: &str, folder: &Path) -> Option<PathBuf> {
    save_one_type(owner, suggested, folder, MP4, None)
}

/// A trim is a new copy. The caller asks again if the chosen name is taken.
pub fn save_trim_dialog(
    owner: isize,
    suggested: &str,
    folder: &Path,
    title: &str,
) -> Option<PathBuf> {
    save_one_type(owner, suggested, folder, MP4, Some(title))
}

/// The Save as dialog for a GIF: one file type, "GIF" (`*.gif`), opened in `folder`.
/// Returns the chosen path, or `None` if the user cancelled or the dialog could not open.
pub fn save_gif_dialog(owner: isize, suggested: &str, folder: &Path) -> Option<PathBuf> {
    save_one_type(owner, suggested, folder, ("GIF", "*.gif", "gif"), None)
}

fn save_one_type(
    owner: isize,
    suggested: &str,
    folder: &Path,
    (type_name, spec, extension): (&str, &str, &str),
    trim_title: Option<&str>,
) -> Option<PathBuf> {
    let _com = Com::init(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
    let folder_name = wide_path(folder);
    let type_name = wide(type_name);
    let spec = wide(spec);
    let extension = wide(extension);
    let file_name = wide(suggested);
    let types = [COMDLG_FILTERSPEC {
        pszName: PCWSTR(type_name.as_ptr()),
        pszSpec: PCWSTR(spec.as_ptr()),
    }];
    let parent = (owner != 0).then_some(HWND(owner as *mut core::ffi::c_void));
    // SAFETY: as in `save_as_dialog_in`: COM is initialised on this thread (`_com`), every
    // string is NUL-terminated and outlives the dialog, and a stale `owner` only makes `Show`
    // fail.
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        dialog.SetFileTypes(&types).ok()?;
        dialog.SetFileTypeIndex(1).ok()?;
        dialog
            .SetDefaultExtension(PCWSTR(extension.as_ptr()))
            .ok()?;
        dialog.SetFileName(PCWSTR(file_name.as_ptr())).ok()?;
        // A folder that is gone or cannot be parsed only loses the suggestion.
        if let Ok(item) =
            SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(folder_name.as_ptr()), None)
        {
            let _ = dialog.SetFolder(&item);
        }
        let options = dialog.GetOptions().ok()? | FOS_FORCEFILESYSTEM;
        if let Some(title) = trim_title {
            let title = wide(title);
            dialog.SetTitle(PCWSTR(title.as_ptr())).ok()?;
            dialog.SetOptions(options & !FOS_OVERWRITEPROMPT).ok()?;
        } else {
            dialog.SetOptions(options | FOS_OVERWRITEPROMPT).ok()?;
        }
        // Cancelling gives an error too.
        dialog.Show(parent).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = raw.to_string();
        CoTaskMemFree(Some(raw.0.cast_const().cast()));
        Some(PathBuf::from(path.ok()?))
    }
}

/// The picture format a file's extension names (`.png`, `.jpg`, `.jpeg`, any case).
pub fn format_of(path: &Path) -> Option<ImageFormat> {
    let ext = path.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("png") {
        Some(ImageFormat::Png)
    } else if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") {
        Some(ImageFormat::Jpg)
    } else {
        None
    }
}

/// `s` as a NUL-terminated UTF-16 string.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// `p` as a NUL-terminated UTF-16 string without lossy UTF-8 conversion.
fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::decode_png;
    use crate::encode::tests::pattern;
    use snip_settings::ImageFormat;
    use std::path::{Path, PathBuf};

    /// An empty folder for one test under the workspace's `target\tmp` (never on C:).
    fn fresh_dir(test: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/snip-output-save")
            .join(test);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Of what lies in the screenshots folder, only the old temporaries of a save whose
    /// process ended go: nothing young, nothing of a running process, no other name and no
    /// folder.
    #[test]
    fn only_old_temporaries_of_ended_saves_are_swept() {
        let dir = fresh_dir("sweep");
        let old = std::time::SystemTime::now() - LEFTOVER_AGE - std::time::Duration::from_secs(60);
        let gone = [
            "~Screenshot 1.png.44-0.facet-tmp",
            "~a.JPG.44-3.facet-tmp",
            "~44-4.facet-tmp",
        ];
        let kept = [
            "~Screenshot 1.png.88-0.facet-tmp",
            "~Recording.mp4.44-0.facet-tmp",
            "~Screenshot 1.png.44.facet-tmp",
            "~Screenshot 1.png.+44-0.facet-tmp",
            "~Screenshot 1.png.44-.facet-tmp",
            "Screenshot 1.png.44-0.facet-tmp",
            "~Screenshot 1.png.44-0.facet-tmp.png",
            "~-.facet-tmp",
            "Screenshot 1.png",
            // Names no save makes: a name too long to be kept in one, padded numbers, and
            // process ids Windows never gives.
            &format!("~{}.jpg.44-1.facet-tmp", "a".repeat(75)),
            "~mine.png.0000000044-0.facet-tmp",
            "~mine.png.44-00001.facet-tmp",
            "~0-1.facet-tmp",
            "~mine.png.45-0.facet-tmp",
        ];
        for name in gone.iter().chain(&kept) {
            let f = std::fs::File::create(dir.join(name)).unwrap();
            f.set_modified(old).unwrap();
        }
        let young = "~young.png.44-0.facet-tmp";
        std::fs::write(dir.join(young), b"x").unwrap();
        std::fs::create_dir(dir.join("~folder.png.44-0.facet-tmp")).unwrap();
        // Also what this very code names its temporaries is recognised.
        let own = temporary_path(&dir, "Screenshot 2.png");
        let own = own.file_name().unwrap().to_str().unwrap();
        assert_eq!(temporary_owner(own), Some(std::process::id()));

        assert_eq!(sweep_leftovers(&dir, &|pid| pid != 88), gone.len());
        assert!(gone.iter().all(|n| !dir.join(n).exists()));
        assert!(kept.iter().all(|n| dir.join(n).exists()));
        assert!(dir.join(young).exists() && dir.join("~folder.png.44-0.facet-tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_cancelled_dialog_is_an_expected_exit() {
        use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, ERROR_CANCELLED};
        assert!(cancelled(ERROR_CANCELLED.to_hresult()));
        assert!(!cancelled(E_FAIL));
        assert!(!cancelled(E_ACCESSDENIED));
    }

    /// A file that appeared under the chosen name after it was picked (another program
    /// saving in the same second) is never replaced: the save takes the next number. Save
    /// as, which asked the user, still replaces.
    #[test]
    fn an_automatic_save_never_replaces_a_file_that_appeared_meanwhile() {
        let dir = fresh_dir("appeared");
        let name = "Screenshot 2026-12-23 101500.png";
        let theirs = b"another program's picture".to_vec();
        std::fs::write(dir.join(name), &theirs).unwrap();
        let outcome = save_encoded(b"ours", &dir, name, ImageFormat::Png);
        let numbered = dir.join("Screenshot 2026-12-23 101500 (2).png");
        assert_eq!(outcome, SaveOutcome::Saved(numbered.clone()));
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), theirs);
        assert_eq!(std::fs::read(&numbered).unwrap(), b"ours");

        let replaced = save_encoded_replacing(b"chosen", &dir, name, ImageFormat::Png);
        assert_eq!(replaced, SaveOutcome::Saved(dir.join(name)));
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"chosen");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert_eq!(left.len(), 2, "no temporary left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn separate_windows_names_do_not_cancel_each_others_saves() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let dir = fresh_dir("separate-names");
        // A verbatim path keeps its trailing period.
        let literal = dir.canonicalize().unwrap();
        let wide = |unit| {
            let mut s = OsString::from_wide(&[unit]);
            s.push(".png");
            s
        };
        for (one, two) in [
            (dir.join("Straße.png"), dir.join("STRASSE.PNG")),
            (dir.join("Straße/test.png"), dir.join("STRASSE/test.png")),
            (literal.join("verbatim.png."), literal.join("verbatim.png")),
            (dir.join(wide(0xd800)), dir.join(wide(0xd801))),
        ] {
            let first = Replacement::new(one.clone());
            let second = Replacement::new(two.clone());
            assert_eq!(
                second.write(b"two", ImageFormat::Png),
                SaveOutcome::Saved(two.clone())
            );
            assert_eq!(
                first.write(b"one", ImageFormat::Png),
                SaveOutcome::Saved(one.clone())
            );
            assert_eq!(std::fs::read(one).unwrap(), b"one");
            assert_eq!(std::fs::read(two).unwrap(), b"two");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_older_save_cannot_replace_the_same_windows_name() {
        let dir = fresh_dir("same-name");
        let target = dir.join("Zürich.png");
        for name in ["ZÜRICH.PNG", "Zürich.png. "] {
            let first = Replacement::new(dir.join(name));
            let second = Replacement::new(target.clone());
            assert_eq!(
                second.write(b"two", ImageFormat::Png),
                SaveOutcome::Saved(target.clone())
            );
            assert!(matches!(
                first.write(b"one", ImageFormat::Png),
                SaveOutcome::NeedsOtherFolder {
                    stage: SaveStage::Superseded,
                    ..
                }
            ));
            assert_eq!(std::fs::read(&target).unwrap(), b"two");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_large_edited_png_honours_replacement_order_and_keeps_the_same_bytes() {
        let dir = fresh_dir("edited-stripes");
        let target = dir.join("test.png");
        let early = Replacement::new(target.clone());
        let latest = Replacement::new(target.clone());
        let crop = snip_geometry::Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let mut base = Bitmap::new(crop.size());
        base.bgra.fill(255);
        let edge = snip_geometry::Rect { top: 2159, ..crop };
        let mark = Bitmap::new(edge.size());
        let rows = EditedPicture::new(Arc::new(base), crop, vec![(edge, mark)]).unwrap();
        assert_eq!(
            rows.write(&latest, ImageFormat::Png),
            SaveOutcome::Saved(target.clone())
        );
        let want = encode_png(&rows.bitmap().unwrap());
        assert!(!want.is_empty());
        assert!(std::fs::read(&target).unwrap() == want);
        assert!(matches!(
            rows.write(&early, ImageFormat::Png),
            SaveOutcome::NeedsOtherFolder {
                stage: SaveStage::Superseded,
                ..
            }
        ));
        assert!(std::fs::read(&target).unwrap() == want);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_file(target).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    /// A folder deeper than Windows' old 260-character limit takes automatic saves, and
    /// still never replaces a file.
    #[test]
    fn an_automatic_save_works_in_a_very_deep_folder() {
        let top = fresh_dir("deep");
        let deep = (0..6).fold(top.clone(), |d, _| d.join("d".repeat(50)));
        for name in ["a.png", "a (2).png"] {
            let outcome = save_encoded(b"ours", &deep, "a.png", ImageFormat::Png);
            assert_eq!(outcome, SaveOutcome::Saved(deep.join(name)));
            assert_eq!(std::fs::read(deep.join(name)).unwrap(), b"ours");
        }
        let _ = std::fs::remove_dir_all(&top);
    }

    #[test]
    fn a_file_written_for_a_moment_takes_a_free_name() {
        let dir = fresh_dir("unique");
        std::fs::write(dir.join("a.png"), b"theirs").unwrap();
        let path = write_unique(&dir, "a.png", b"ours").unwrap();
        assert_eq!(path, dir.join("a (2).png"));
        assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), b"theirs");
        assert_eq!(std::fs::read(path).unwrap(), b"ours");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tracked_unique_file_allows_receiver_operations_and_checks_identity() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = fresh_dir("unique-tracked");

        // Receiver can read exclusively (share_mode = 0), move or delete while tracked.
        let tracked = write_unique_tracked(&dir, "shot.png", b"ours").unwrap();
        let exclusive = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(tracked.path())
            .expect("attributes handle must not block exclusive read");
        drop(exclusive);
        let moved = dir.join("moved.png");
        std::fs::rename(tracked.path(), &moved).unwrap();
        std::fs::write(tracked.path(), b"replacement").unwrap();
        let path = tracked.path().to_path_buf();
        tracked.remove();
        assert_eq!(std::fs::read(&moved).unwrap(), b"ours");
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");

        // Receiver can delete the tracked file while it is still tracked.
        let deletable = write_unique_tracked(&dir, "del.png", b"bye").unwrap();
        std::fs::remove_file(deletable.path()).unwrap();
        drop(deletable);
        assert!(!dir.join("del.png").exists());

        // When identity could not be checked, remove leaves the file for the sweep.
        let unknown = dir.join("unknown.png");
        std::fs::write(&unknown, b"keep").unwrap();
        UniqueFile::without_identity(unknown.clone()).remove();
        assert_eq!(std::fs::read(&unknown).unwrap(), b"keep");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_folder_is_created() {
        let folder = fresh_dir("missing").join("a").join("b");
        let b = pattern(40, 30);
        let outcome = auto_save(
            &b,
            &folder,
            "Screenshot 2026-11-19 101500.png",
            ImageFormat::Png,
        );
        let SaveOutcome::Saved(path) = outcome else {
            panic!("not saved: {outcome:?}");
        };
        assert_eq!(path, folder.join("Screenshot 2026-11-19 101500.png"));
        assert_eq!(decode_png(&std::fs::read(&path).unwrap()), Some(b));
    }

    #[test]
    fn unwritable_folder_asks_for_another() {
        let file = fresh_dir("unwritable").join("not a folder");
        std::fs::write(&file, b"x").unwrap();
        let outcome = auto_save(&pattern(8, 8), &file, "shot.png", ImageFormat::Png);
        assert!(
            matches!(outcome, SaveOutcome::NeedsOtherFolder { .. }),
            "{outcome:?}"
        );
    }

    #[test]
    fn occupied_screenshot_temporaries_survive_and_the_save_tries_another_name() {
        let dir = fresh_dir("occupied");
        let long = format!("{}.png", "x".repeat(90));
        for (name, replace) in [("shot.png", true), (long.as_str(), false)] {
            let previous = temporary_path(&dir, name);
            let stem = previous.file_stem().unwrap().to_str().unwrap();
            let last: u32 = stem.rsplit_once('-').unwrap().1.parse().unwrap();
            // Leave room for other tests sharing the process counter under cargo test.
            let occupied: Vec<_> = (last + 1..=last + 64)
                .map(|n| {
                    let path = dir.join(temporary_name(Some(name), std::process::id(), n));
                    std::fs::write(&path, b"theirs").unwrap();
                    path
                })
                .collect();
            let outcome = if replace {
                save_encoded_replacing(b"ours", &dir, name, ImageFormat::Png)
            } else {
                save_encoded(b"ours", &dir, name, ImageFormat::Png)
            };
            assert!(
                occupied
                    .iter()
                    .all(|p| std::fs::read(p).is_ok_and(|v| v == b"theirs"))
            );
            assert_eq!(outcome, SaveOutcome::Saved(dir.join(name)));
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"ours");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_temporary_file_is_left() {
        // Each format saves into a folder of its own, where nothing was ever deleted: on
        // Windows a deleted file can stay listed for a moment while another program (a virus
        // scanner, the indexer) still has it open.
        for format in [ImageFormat::Png, ImageFormat::Jpg] {
            let (dir, name) = match format {
                ImageFormat::Png => ("temporary-png", "shot.png"),
                ImageFormat::Jpg => ("temporary-jpg", "shot.jpg"),
            };
            let folder = fresh_dir(dir);
            let outcome = auto_save(&pattern(16, 16), &folder, name, format);
            assert!(matches!(outcome, SaveOutcome::Saved(_)), "{outcome:?}");
            assert!(folder.join(name).is_file(), "{format:?}");
            let list = || -> Vec<String> {
                std::fs::read_dir(&folder)
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            };
            // Give Windows up to 1 s to finish any late bookkeeping.
            let end = std::time::Instant::now() + std::time::Duration::from_secs(1);
            let mut files = list();
            while files != [name] && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(20));
                files = list();
            }
            assert!(
                !files.iter().any(|f| f.ends_with(".facet-tmp")),
                "{format:?}: {files:?}"
            );
            assert_eq!(files, [name], "{format:?}");
        }
    }

    #[test]
    fn format_of_matches_case_insensitively() {
        assert_eq!(format_of(Path::new("a.png")), Some(ImageFormat::Png));
        assert_eq!(format_of(Path::new("a.PNG")), Some(ImageFormat::Png));
        assert_eq!(format_of(Path::new("a.jpg")), Some(ImageFormat::Jpg));
        assert_eq!(format_of(Path::new("a.JPEG")), Some(ImageFormat::Jpg));
        assert_eq!(format_of(Path::new("a.bmp")), None);
        assert_eq!(format_of(Path::new("no_ext")), None);
    }

    #[test]
    fn long_file_name_uses_a_short_temporary_name_and_empty_bitmap_fails_cleanly() {
        let dir = fresh_dir("long-name");
        let long = format!("{}.png", "a".repeat(120));
        let temp = temporary_path(&dir, &long);
        let temp_name = temp.file_name().unwrap().to_str().unwrap();
        assert!(temp_name.len() < 40, "{temp_name}");
        assert!(temp_name.ends_with(".facet-tmp"));
        let outcome = auto_save(&pattern(4, 4), &dir, &long, ImageFormat::Png);
        assert!(matches!(outcome, SaveOutcome::Saved(_)), "{outcome:?}");

        let empty = Bitmap::new(snip_geometry::Size { w: 0, h: 0 });
        let outcome = auto_save(&empty, &dir, "empty.png", ImageFormat::Png);
        assert!(
            matches!(
                outcome,
                SaveOutcome::NeedsOtherFolder {
                    kind: SaveFailure::Other,
                    ..
                }
            ),
            "{outcome:?}"
        );
    }

    #[test]
    fn checked_save_as_preserves_late_arrival_and_replaces_confirmed_file() {
        let dir = fresh_dir("checked-save-as");
        let target = dir.join("chosen.png");
        let free = Replacement::checked(target.clone());
        std::fs::write(&target, b"theirs").unwrap();
        let outcome = free.write(b"ours", ImageFormat::Png);
        assert!(
            matches!(
                outcome,
                SaveOutcome::NeedsOtherFolder {
                    kind: SaveFailure::AlreadyExists,
                    stage: SaveStage::Replace,
                    ..
                }
            ),
            "{outcome:?}"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"theirs");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

        // Large edited PNG rows go through the same checked replacement.
        let edited_target = dir.join("edited.png");
        let edited_req = Replacement::checked(edited_target.clone());
        let crop = snip_geometry::Rect {
            left: 0,
            top: 0,
            right: 64,
            bottom: 32,
        };
        let rows = EditedPicture::new(Arc::new(pattern(64, 32)), crop, Vec::new()).unwrap();
        std::fs::write(&edited_target, b"theirs-edited").unwrap();
        assert!(matches!(
            rows.write(&edited_req, ImageFormat::Png),
            SaveOutcome::NeedsOtherFolder {
                kind: SaveFailure::AlreadyExists,
                stage: SaveStage::Replace,
                ..
            }
        ));
        assert_eq!(std::fs::read(&edited_target).unwrap(), b"theirs-edited");

        // When the file already existed at dialog confirmation, Replace still overwrites.
        let confirmed = Replacement::checked(target.clone());
        assert_eq!(
            confirmed.write(b"confirmed", ImageFormat::Png),
            SaveOutcome::Saved(target.clone())
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"confirmed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn follow_up_save_replaces_only_after_new_save_landed() {
        let dir = fresh_dir("follow-up");
        let ok_path = dir.join("ok.png");
        let first = Replacement::checked(ok_path.clone());
        let second = first.follow();
        assert_eq!(
            first.write(b"first", ImageFormat::Png),
            SaveOutcome::Saved(ok_path.clone())
        );
        assert_eq!(
            second.write(b"second", ImageFormat::Png),
            SaveOutcome::Saved(ok_path.clone())
        );
        assert_eq!(std::fs::read(&ok_path).unwrap(), b"second");

        let blocked = dir.join("blocked.png");
        let first = Replacement::checked(blocked.clone());
        let second = first.follow();
        std::fs::write(&blocked, b"other").unwrap();
        assert!(matches!(
            first.write(b"first", ImageFormat::Png),
            SaveOutcome::NeedsOtherFolder {
                kind: SaveFailure::AlreadyExists,
                ..
            }
        ));
        assert!(matches!(
            second.write(b"second", ImageFormat::Png),
            SaveOutcome::NeedsOtherFolder {
                kind: SaveFailure::AlreadyExists,
                ..
            }
        ));
        assert_eq!(std::fs::read(&blocked).unwrap(), b"other");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsupported_no_replace_move_keeps_rename_fallback_when_free() {
        use windows::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION,
            ERROR_NOT_SUPPORTED,
        };
        let dir = fresh_dir("unsupported-move");
        for (i, code) in [
            ERROR_NOT_SUPPORTED,
            ERROR_INVALID_FUNCTION,
            ERROR_CALL_NOT_IMPLEMENTED,
        ]
        .into_iter()
        .enumerate()
        {
            let src = dir.join(format!("src-{i}.tmp"));
            let dst = dir.join(format!("dst-{i}.png"));
            std::fs::write(&src, b"ours").unwrap();
            place_new_with(&src, &dst, |_, _| {
                Err(std::io::Error::from_raw_os_error(code.0 as i32))
            })
            .unwrap();
            assert_eq!(std::fs::read(&dst).unwrap(), b"ours");

            // Even on a drive without native no-replace rename, a present file is kept.
            let src2 = dir.join(format!("src2-{i}.tmp"));
            std::fs::write(&src2, b"second").unwrap();
            let err = place_new_with(&src2, &dst, |_, _| {
                Err(std::io::Error::from_raw_os_error(code.0 as i32))
            })
            .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read(&dst).unwrap(), b"ours");
            let _ = std::fs::remove_file(&src2);
        }
        // Non-unsupported errors never fall back to rename.
        let src = dir.join("denied.tmp");
        let dst = dir.join("denied.png");
        std::fs::write(&src, b"ours").unwrap();
        let err = place_new_with(&src, &dst, |_, _| {
            Err(std::io::Error::from_raw_os_error(
                ERROR_ACCESS_DENIED.0 as i32,
            ))
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(!dst.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
