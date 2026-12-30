//! At Stop: the fragmented MP4 rewritten as a plain MP4 (D6). Only the container changes; the
//! encoded video and sound stay as they are. The file is finished in place when it is one
//! Facet's recorder wrote ([`crate::finish`]: the index only, the samples never move), else
//! copied whole through Media Foundation into a new file.

#![allow(unsafe_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Media::MediaFoundation::{
    IMFSample, MF_E_INVALIDSTREAMNUMBER, MF_MT_SUBTYPE, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_SOURCE_READER_ANY_STREAM, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MF_SOURCE_READERF_STREAMTICK, MF_TRANSCODE_CONTAINERTYPE, MFSampleExtension_CleanPoint,
    MFTranscodeContainerType_MPEG4, MFVideoFormat_H264,
};
use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::core::HSTRING;

use crate::MediaError;
use crate::encoder::{MfRuntime, attributes, mf, mf_write};
use crate::finish::{InPlace, already_plain, finish_in_place};
use crate::media_file;

/// What the Save dialog's destination allowed before work started.
/// An unoccupied name can only be claimed with a no-replace move.
#[derive(Clone, Copy)]
pub struct Destination<'a> {
    path: &'a Path,
    replace: bool,
}

impl<'a> Destination<'a> {
    /// Inspect immediately on returning from a dialog with overwrite confirmation.
    pub fn checked(path: &'a Path) -> std::io::Result<Self> {
        Ok(Self {
            path,
            replace: path.try_exists()?,
        })
    }

    /// The chosen output path.
    pub fn path(self) -> &'a Path {
        self.path
    }

    /// Publish the complete sibling file.
    pub fn place(self, stage: &Path) -> std::io::Result<()> {
        if self.replace {
            std::fs::rename(stage, self.path)
        } else {
            move_new(stage, self.path)
        }
    }
}

/// Renames `from` to `to` in the same folder, failing (`AlreadyExists`) rather than
/// replacing a file at `to`.
pub fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from_w, to_w) = (
        HSTRING::from(long_form(from).as_os_str()),
        HSTRING::from(long_form(to).as_os_str()),
    );
    // SAFETY: both strings are NUL-terminated and live through the call. Without
    // MOVEFILE_REPLACE_EXISTING the move fails when `to` exists.
    unsafe { MoveFileExW(&from_w, &to_w, MOVEFILE_WRITE_THROUGH) }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xffff))
}

/// `path` in Windows' extended-length form (`\\?\...`) near or past `MAX_PATH`, which plain
/// Win32 calls such as `MoveFileExW` need; shorter paths as they are.
fn long_form(path: &Path) -> PathBuf {
    const SHORT: usize = 240;
    if path.as_os_str().len() < SHORT {
        return path.to_path_buf();
    }
    match (path.parent().map(std::fs::canonicalize), path.file_name()) {
        (Some(Ok(folder)), Some(name)) => folder.join(name),
        _ => path.to_path_buf(),
    }
}

/// A temporary beside `path`, named as `snip-output` names its temporaries:
/// `~<name>.<pid>-<n>.facet-tmp`, falling back to `~facet.<pid>-<n>.facet-tmp` when the name
/// is long, already a temporary, or would push the path near Windows' `MAX_PATH`.
pub(crate) fn temporary_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.is_empty() && name.len() <= 64 && !name.starts_with('~') {
        let candidate = path.with_file_name(format!("~{name}.{pid}-{n}.facet-tmp"));
        if candidate.as_os_str().len() <= 240 {
            return candidate;
        }
    }
    path.with_file_name(format!("~facet.{pid}-{n}.facet-tmp"))
}

/// Own a fresh sibling before writing or arming cleanup. A name from a counter can
/// already belong to an earlier run or another computer writing to the same folder.
pub fn reserve_temporary(next: impl Fn() -> PathBuf) -> std::io::Result<(PathBuf, std::fs::File)> {
    for _ in 0..1000 {
        let path = next();
        match std::fs::File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// Media Foundation opens the file by name. Reserve it first and leave the empty
/// file in place for the sink to overwrite.
pub(crate) fn reserve_media_path(dst: &Path) -> Result<PathBuf, MediaError> {
    reserve_temporary(|| temporary_path(dst))
        .map(|(path, _)| path)
        .map_err(|e| MediaError::Disk(format!("cannot reserve a video file: {e}")))
}

/// Rewrites the fragmented MP4 at `fragmented` as a plain MP4, without re-encoding: in place
/// when it can ([`crate::finish`]), else into a temporary file in the same folder that then
/// replaces it. On failure or after `timeout` (which bounds the copy) the fragmented file
/// stays as it is (it plays), the temporary is removed and the error is logged and returned.
pub fn remux_to_plain(fragmented: &Path, timeout: Duration) -> Result<(), MediaError> {
    remux_unless(fragmented, timeout, &|| false)
}

/// How often a running remux asks `cancelled`.
const CANCEL_CHECK: Duration = Duration::from_millis(20);

/// [`remux_to_plain`], given up (`Err(Cancelled)`, the file as it was, no temporary) as soon
/// as `cancelled` returns true; it is asked every 20 ms while the copy runs.
pub fn remux_unless(
    fragmented: &Path,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), MediaError> {
    let _lock = RemuxLock::take(fragmented, lock_wait(timeout), cancelled)?;
    match in_place(fragmented, &|_| true, cancelled) {
        InPlaceOutcome::Copy => {
            if already_plain(fragmented) {
                return Ok(());
            }
            copy_unless(fragmented, timeout, cancelled)
        }
        InPlaceOutcome::Done(r) => r,
    }
}

/// The longest a remux waits for another one of the same file. A remux of Facet's own clip
/// takes milliseconds (only its index is written); one still running after this is a stuck
/// holder, and the clip stays as it is (it plays), as on any other failure.
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(5);

/// How long a remux limited to `timeout` waits for the lock: [`LOCK_WAIT`] at most.
fn lock_wait(timeout: Duration) -> Duration {
    timeout.min(LOCK_WAIT)
}

/// One remux of a file at a time, across threads and processes: two clip windows on one
/// fragmented clip, or a clip window and Stop. A pass that read the file before another
/// finished it would append at the old end and, on a write error, cut the other's `moov`
/// off; a copy would rename a stale file over it. Each takes this named mutex (per path)
/// around its whole remux, then checks the file again ([`already_plain`]). Held until
/// dropped, on the thread that took it.
pub(crate) struct RemuxLock(HANDLE);

impl RemuxLock {
    /// Waits up to `wait` for the lock of `path`; `Err(Cancelled)` once `cancelled` returns
    /// true (asked every 20 ms), an error once `wait` has passed. A holder that died frees
    /// it at once (an abandoned mutex).
    pub(crate) fn take(
        path: &Path,
        wait: Duration,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<RemuxLock, MediaError> {
        let name = HSTRING::from(lock_name(path));
        let end = Instant::now() + wait;
        // SAFETY: plain call with a valid name; the handle is closed below or by `RemuxLock`.
        let handle = unsafe { CreateMutexW(None, false, &name) }.map_err(mf("CreateMutexW"))?;
        let step = u32::try_from(CANCEL_CHECK.as_millis()).unwrap_or(20);
        loop {
            // SAFETY: `handle` is a valid mutex handle.
            let r = unsafe { WaitForSingleObject(handle, step) };
            if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
                return Ok(RemuxLock(handle));
            }
            let out_of_time = r == WAIT_TIMEOUT && Instant::now() >= end;
            if r != WAIT_TIMEOUT || out_of_time || cancelled() {
                // SAFETY: not owned, so only closed.
                let _ = unsafe { CloseHandle(handle) };
                return Err(if out_of_time {
                    MediaError::Encoder("remux lock: still held by another remux".to_owned())
                } else if r == WAIT_TIMEOUT {
                    MediaError::Cancelled
                } else {
                    MediaError::Encoder(format!("remux lock: wait {:#x}", r.0))
                });
            }
        }
    }
}

impl Drop for RemuxLock {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a mutex this thread owns (the wait succeeded); released and
        // closed once, here.
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// The lock's name for `path`: in Facet's private namespace, which no lower program and no
/// other account can take first (`snip_names::private`; the session's namespace when that
/// cannot be made), a hash of the full path in lower
/// case (FNV-1a, the same in every build and process), since a name holds no `\`.
fn lock_name(path: &Path) -> String {
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for c in full.to_string_lossy().chars().flat_map(char::to_lowercase) {
        let c = if c == '/' { '\\' } else { c };
        let mut buf = [0u8; 4];
        for &b in c.encode_utf8(&mut buf).as_bytes() {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    let short = format!("facet-remux-{hash:016x}");
    snip_names::private(&short).unwrap_or_else(|| format!("Local\\{short}"))
}

/// The copy through Media Foundation alone, never in place: the reference the in-place pass is
/// tested against.
#[doc(hidden)]
pub fn remux_by_copy(fragmented: &Path, timeout: Duration) -> Result<(), MediaError> {
    let _lock = RemuxLock::take(fragmented, lock_wait(timeout), &|| false)?;
    copy_unless(fragmented, timeout, &|| false)
}

/// What [`in_place`] leaves to its caller.
pub(crate) enum InPlaceOutcome {
    /// Finished, cancelled, or failed after its commit (the file plays as a plain MP4).
    Done(Result<(), MediaError>),
    /// Refused or failed before its commit, the file as it was: copy it instead.
    Copy,
}

/// The in-place pass ([`crate::finish`]), with its log lines.
pub(crate) fn in_place(
    path: &Path,
    room: &dyn Fn(u64) -> bool,
    cancelled: &dyn Fn() -> bool,
) -> InPlaceOutcome {
    match finish_in_place(path, room, cancelled) {
        Ok(()) | Err(InPlace::AlreadyPlain) => InPlaceOutcome::Done(Ok(())),
        Err(InPlace::Cancelled) => InPlaceOutcome::Done(Err(MediaError::Cancelled)),
        Err(InPlace::Failed {
            error,
            committed: true,
        }) => {
            tracing::warn!("finish in place failed after its commit (the clip plays): {error}");
            InPlaceOutcome::Done(Err(MediaError::Disk(format!(
                "finish in place of {}: {error}",
                path.display()
            ))))
        }
        Err(e) => {
            tracing::info!("finish in place not done ({e}); copying instead");
            InPlaceOutcome::Copy
        }
    }
}

/// The copy through Media Foundation: [`remux_unless`] without the in-place pass.
pub(crate) fn copy_unless(
    fragmented: &Path,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), MediaError> {
    let temp = reserve_media_path(fragmented)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let job = {
        let (from, to, cancel) = (fragmented.to_path_buf(), temp.clone(), cancel.clone());
        std::thread::Builder::new()
            .name("remux".into())
            .spawn(move || {
                let _ = tx.send(copy(&from, &to, &cancel));
            })
            .map_err(|e| {
                let _ = std::fs::remove_file(&temp);
                MediaError::Encoder(format!("remux thread: {e}"))
            })?
    };
    let copying = Instant::now();
    let deadline = copying + timeout;
    let result = loop {
        if cancelled() {
            cancel.store(true, Ordering::Relaxed);
            break Err(MediaError::Cancelled);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(CANCEL_CHECK)) {
            Ok(r) => break r,
            Err(mpsc::RecvTimeoutError::Timeout) if left > CANCEL_CHECK => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cancel.store(true, Ordering::Relaxed);
                break Err(MediaError::Encoder(format!(
                    "remux took over {} ms",
                    timeout.as_millis()
                )));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err(MediaError::Encoder("remux thread ended".into()));
            }
        }
    };
    // After a timeout or a cancel the copy stops at its next sample.
    let _ = job.join();
    let copy_ms = copying.elapsed().as_secs_f64() * 1000.0;
    let result = result.and_then(|()| {
        // On the disk before it replaces the original (as `snip-output` saves).
        let flushing = Instant::now();
        let flushed = std::fs::OpenOptions::new()
            .write(true)
            .open(&temp)
            .and_then(|f| f.sync_all());
        let sync_ms = flushing.elapsed().as_secs_f64() * 1000.0;
        // Where a long remux goes: the copy of every sample, or the flush to the disk.
        tracing::info!(copy_ms, sync_ms, "remux: copied and flushed");
        flushed
            .and_then(|()| std::fs::rename(&temp, fragmented))
            .map_err(|e| MediaError::Disk(format!("cannot replace {}: {e}", fragmented.display())))
    });
    if let Err(e) = &result {
        let _ = std::fs::remove_file(&temp);
        tracing::warn!(
            cause = e.category(),
            "remux failed, the fragmented file stays"
        );
    }
    result
}

/// Copies every stream's samples from `from` into a new plain MP4 at `to`.
fn copy(from: &Path, to: &Path, cancel: &AtomicBool) -> Result<(), MediaError> {
    let _mf = MfRuntime::start()?;
    let a = attributes(2)?;
    // SAFETY: plain Media Foundation calls on objects this function owns; every out pointer is
    // valid for its call. The reader and writer are released before `_mf`.
    unsafe {
        let reader = media_file::reader(&HSTRING::from(from.as_os_str()), None)
            .map_err(mf("MFCreateSourceReaderFromURL"))?;
        a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)
            .map_err(mf("container type"))?;
        a.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)
            .map_err(mf("throttling"))?;
        let writer =
            media_file::reserved_writer(to, &a).map_err(mf_write("MFCreateSinkWriterFromURL"))?;
        // Each stream in its stored (compressed) type: without an input type the sink writer
        // passes the samples through.
        let mut streams = Vec::new();
        let mut h264 = Vec::new();
        for i in 0u32.. {
            match reader.GetNativeMediaType(i, 0) {
                Ok(t) => {
                    reader
                        .SetStreamSelection(i, true)
                        .map_err(mf("SetStreamSelection"))?;
                    streams.push(writer.AddStream(&t).map_err(mf("AddStream"))?);
                    h264.push(t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_H264));
                }
                Err(e) if e.code() == MF_E_INVALIDSTREAMNUMBER => break,
                Err(e) => return Err(mf("GetNativeMediaType")(e)),
            }
        }
        writer.BeginWriting().map_err(mf_write("BeginWriting"))?;
        let mut ended = vec![false; streams.len()];
        while ended.contains(&false) {
            if cancel.load(Ordering::Relaxed) {
                return Err(MediaError::Cancelled);
            }
            let (mut index, mut flags, mut time) = (0u32, 0u32, 0i64);
            let mut sample: Option<IMFSample> = None;
            reader
                .ReadSample(
                    MF_SOURCE_READER_ANY_STREAM.0 as u32,
                    0,
                    Some(&mut index),
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )
                .map_err(mf("ReadSample"))?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(MediaError::Encoder(
                    "remux: the source reader failed".into(),
                ));
            }
            let Some(&out) = streams.get(index as usize) else {
                continue;
            };
            if let Some(s) = sample {
                if h264.get(index as usize).copied().unwrap_or(false) {
                    keep_key_flag_on_idr_only(&s)?;
                }
                writer
                    .WriteSample(out, &s)
                    .map_err(mf_write("WriteSample"))?;
            }
            if flags & MF_SOURCE_READERF_STREAMTICK.0 as u32 != 0 {
                writer
                    .SendStreamTick(out, time)
                    .map_err(mf("SendStreamTick"))?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                ended[index as usize] = true;
            }
        }
        writer.Finalize().map_err(mf_write("Finalize"))
    }
}

/// Clears the key frame mark of an H.264 sample that is not an IDR picture. The fragmented
/// MP4 sink marks the frame where it starts its first fragment as a key frame even when it
/// is a P-frame (with the parameter sets put in front of it); a seek that starts decoding
/// there shows the wrong frame.
fn keep_key_flag_on_idr_only(s: &IMFSample) -> Result<(), MediaError> {
    // SAFETY: the buffer stays locked while its `len` bytes are read; plain attribute calls
    // on a live sample.
    unsafe {
        if s.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) == 0 {
            return Ok(());
        }
        // A frame that cannot be read, or holds no slice this parser knows, keeps its mark:
        // a doubtful key frame costs a slower seek, a lost one costs every seek after it.
        let Ok(buf) = s.ConvertToContiguousBuffer() else {
            return Ok(());
        };
        let (mut p, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
        if buf.Lock(&mut p, None, Some(&mut len)).is_err() {
            return Ok(());
        }
        let first = if !p.is_null() && len > 0 {
            first_slice_type(std::slice::from_raw_parts(p, len as usize))
        } else {
            None
        };
        buf.Unlock().map_err(mf("Unlock"))?;
        if first.is_some_and(|t| t != IDR_SLICE) {
            s.SetUINT32(&MFSampleExtension_CleanPoint, 0)
                .map_err(mf("CleanPoint"))?;
        }
    }
    Ok(())
}

/// NAL unit type of a slice of an IDR picture.
pub(crate) const IDR_SLICE: u8 = 5;

/// The NAL unit type of the first slice (type 1 to 5) in an H.264 sample, start-code
/// delimited (Annex B) or with 4-byte lengths. Stops there: the units before it (delimiter,
/// parameter sets, SEI) are short, so this reads a few dozen bytes of a frame.
pub(crate) fn first_slice_type(data: &[u8]) -> Option<u8> {
    let is_slice = |t: u8| (1..=5).contains(&t);
    if data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1]) {
        let mut i = 0;
        while i + 3 < data.len() {
            if data[i..i + 3] == [0, 0, 1] {
                let t = data[i + 3] & 0x1f;
                if is_slice(t) {
                    return Some(t);
                }
                i += 3;
            } else {
                i += 1;
            }
        }
    } else {
        let mut i = 0usize;
        while let Some(l) = data.get(i..i + 4) {
            let t = data.get(i + 4)? & 0x1f;
            if is_slice(t) {
                return Some(t);
            }
            let nal_len = u32::from_be_bytes([l[0], l[1], l[2], l[3]]) as usize;
            i = i.checked_add(4)?.checked_add(nal_len)?;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::first_slice_type;
    use crate::MediaError;
    use std::time::Duration;

    /// A second remux of a file waits for the first and then finds it plain: it writes
    /// nothing, so it can neither append at the old end nor cut the first one's index off.
    #[test]
    #[ignore = "media: needs the GPU encoder; run with --ignored"]
    fn a_second_remux_waits_and_leaves_the_finished_file_alone() {
        let dir = std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/tmp/snip-video"
        ));
        std::fs::create_dir_all(dir).unwrap();
        let clip = dir.join(format!("remux-lock-{}.mp4", std::process::id()));
        struct Gone(std::path::PathBuf);
        impl Drop for Gone {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let _gone = Gone(clip.clone());
        let device = crate::GraphicsDevice::new().unwrap();
        let size = snip_geometry::Size { w: 640, h: 360 };
        crate::write_pattern_clip(&clip, size, 30, 45, &device).unwrap();
        let fragmented = std::fs::read(&clip).unwrap();

        // The first remux holds the lock (as Stop's pass, or another clip window, would).
        let first = super::RemuxLock::take(&clip, super::LOCK_WAIT, &|| false).unwrap();
        const CHECKS: usize = 15;
        let (check, checked) = std::sync::mpsc::sync_channel(CHECKS);
        let second = {
            let clip = clip.clone();
            std::thread::spawn(move || {
                super::remux_unless(&clip, Duration::from_secs(30), &|| {
                    let _ = check.try_send(());
                    false
                })
            })
        };
        // A sleeping thread may not have tried the lock yet. Observe 15
        // actual waits (300 ms at CANCEL_CHECK) with the file untouched.
        // The in-place pass on its own checks for cancellation only twice.
        for _ in 0..CHECKS {
            checked
                .recv_timeout(super::LOCK_WAIT)
                .expect("the second remux did not wait");
        }
        assert!(!second.is_finished(), "the second remux did not wait");
        assert_eq!(std::fs::read(&clip).unwrap(), fragmented);
        crate::finish::finish_in_place(&clip, &|_| true, &|| false).unwrap();
        let finished = std::fs::read(&clip).unwrap();
        drop(first);
        second.join().unwrap().unwrap();
        assert_eq!(std::fs::read(&clip).unwrap(), finished);
        assert!(!crate::clip_is_fragmented(&clip).unwrap());
    }

    /// A lock another holder keeps (a stuck remux, or a program holding its name) ends the
    /// wait after the remux's own limit: the clip stays as it is, nothing hangs.
    #[test]
    fn a_held_lock_ends_the_wait_after_the_limit() {
        let clip = std::env::temp_dir().join(format!("remux-held-{}.mp4", std::process::id()));
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (end_tx, end_rx) = std::sync::mpsc::channel::<()>();
        let holder = {
            let clip = clip.clone();
            std::thread::spawn(move || {
                let lock = super::RemuxLock::take(&clip, super::LOCK_WAIT, &|| false).unwrap();
                held_tx.send(()).unwrap();
                let _ = end_rx.recv();
                drop(lock);
            })
        };
        held_rx.recv().unwrap();
        let started = std::time::Instant::now();
        let r = super::remux_to_plain(&clip, Duration::from_millis(200));
        let waited = started.elapsed();
        end_tx.send(()).unwrap();
        holder.join().unwrap();
        assert!(matches!(r, Err(MediaError::Encoder(_))), "{r:?}");
        assert!(waited < Duration::from_secs(3), "waited {waited:?}");
        assert_eq!(super::lock_wait(Duration::from_secs(60)), super::LOCK_WAIT);
    }

    #[test]
    fn first_slice_type_skips_parameter_sets() {
        // Delimiter, SPS, PPS, then a P slice: the fragmented sink's false key frame.
        let annex_b = [
            0, 0, 0, 1, 9, 0x10, 0, 0, 0, 1, 7, 0x64, 0, 0, 1, 8, 0xee, 0, 0, 1, 1, 0x9a,
        ];
        assert_eq!(first_slice_type(&annex_b), Some(1));
        let idr = [0, 0, 0, 1, 9, 0x10, 0, 0, 0, 1, 0x65, 0x88];
        assert_eq!(first_slice_type(&idr), Some(5));
        let lengths = [0, 0, 0, 2, 9, 0x10, 0, 0, 0, 2, 0x65, 0x88];
        assert_eq!(first_slice_type(&lengths), Some(5));
        assert_eq!(first_slice_type(&[0, 0, 0, 1, 9, 0x10]), None);
        // Malformed huge NAL length must not overflow or loop.
        let malformed = [0xff, 0xff, 0xff, 0xff, 9, 0x10, 0, 0, 0, 2, 0x65, 0x88];
        assert_eq!(first_slice_type(&malformed), None);
    }

    #[test]
    fn temporary_path_stays_short_near_max_path_and_never_double_wraps() {
        let pid = std::process::id();
        // Normal short path keeps `~<name>.<pid>-<n>.facet-tmp`.
        let short = std::path::PathBuf::from(r"D:\clips\Screen Recording 1.mp4");
        let t_short = super::temporary_path(&short);
        let short_name = t_short.file_name().unwrap().to_string_lossy();
        assert!(
            short_name.starts_with(&format!("~Screen Recording 1.mp4.{pid}-"))
                && short_name.ends_with(".facet-tmp"),
            "short temp name changed unexpectedly: {short_name}"
        );

        // A valid clip path below MAX_PATH (260) must keep its temporary below MAX_PATH.
        let deep_dir = format!(
            r"D:\{}\{}\{}",
            "a".repeat(68),
            "b".repeat(68),
            "c".repeat(68)
        );
        let clip = std::path::Path::new(&deep_dir).join("Screen Recording 2026-12-25 123456.mp4");
        assert!(clip.as_os_str().len() < 260);
        let t_deep = super::temporary_path(&clip);
        assert!(
            t_deep.as_os_str().len() < 260,
            "temporary path overflowed MAX_PATH ({} chars): {}",
            t_deep.as_os_str().len(),
            t_deep.display()
        );
        let deep_name = t_deep.file_name().unwrap().to_string_lossy();
        assert!(
            deep_name.starts_with('~') && deep_name.ends_with(".facet-tmp"),
            "unexpected temp name: {deep_name}"
        );
        // Must still carry a dot before `<pid>-<n>` so `temp_owner` recognizes it.
        let stem = deep_name
            .strip_prefix('~')
            .unwrap()
            .strip_suffix(".facet-tmp")
            .unwrap();
        let (_, tail) = stem.rsplit_once('.').unwrap();
        assert_eq!(tail.split_once('-').unwrap().0.parse::<u32>().unwrap(), pid);

        // Chained temporaries (run_trim -> trim -> smart::head_path) must never double-wrap.
        let trim_temp = clip.with_file_name(format!(
            "~Screen Recording 2026-12-25 123456 (trimmed).mp4.{pid}-0.facet-trim"
        ));
        let t2 = super::temporary_path(&trim_temp);
        let t3 = super::temporary_path(&t2);
        for t in [&t2, &t3] {
            let name = t.file_name().unwrap().to_string_lossy();
            assert!(!name.starts_with("~~"), "double-wrapped temp name: {name}");
            assert!(
                t.as_os_str().len() < 260,
                "chained temp path overflowed MAX_PATH ({} chars): {}",
                t.as_os_str().len(),
                t.display()
            );
        }
    }
}
