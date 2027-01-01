//! Work of the clip windows that owns a temporary file beside a clip or a chosen file: a
//! trim, a GIF export, the remux of a fragmented clip as it opens, a Save as copy. The
//! helper waits for it before it ends, so none is killed with its temporary left behind.
//!
//! - Trims, GIF exports and remuxes ([`temp_work_running`]): their window's close cancels
//!   them; the helper waits up to 5 s, then cuts what still runs ([`cut_temp_work`]).
//! - A Save as copy ([`SaveGuard`], [`saves_holding`]) is what the user asked for: it goes
//!   on to the end after its window closes, and the helper stays for it. It is cut only when
//!   it has written nothing for [`SAVE_STALL`] with its window closed. One that fails then
//!   says so in a Windows notification ([`say_not_saved`]), after the unlock when the
//!   session is locked, or in the log when none can be shown or Windows does not say
//!   whether it is.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use snip_win::notification::{ToastText, Toasts, toast_xml};
use tracing::{info, warn};

/// Workers that own a temporary file, running now (Save as copies apart).
static RUNNING: AtomicUsize = AtomicUsize::new(0);
/// The helper is ending and has waited long enough: what still runs stops.
static CUT: AtomicBool = AtomicBool::new(false);
/// Notifications of windows that have gone, being handed to Windows now or waiting for the
/// session's unlock.
static NOTICES: AtomicUsize = AtomicUsize::new(0);

/// How many workers that own a temporary file run now (Save as copies apart).
pub fn temp_work_running() -> usize {
    RUNNING.load(Ordering::SeqCst)
}

/// The helper has waited long enough: every such worker stops at its next check and
/// removes its temporary (`cut` true), or work may run again (`cut` false: the helper is
/// not ending after all). Save as copies are not cut by this.
pub fn cut_temp_work(cut: bool) {
    CUT.store(cut, Ordering::SeqCst);
}

/// Whether the helper has cut the work still running.
pub fn temp_work_cut() -> bool {
    CUT.load(Ordering::SeqCst)
}

/// How many notices of closed windows are not with Windows yet: the helper stays.
pub fn notices_open() -> usize {
    NOTICES.load(Ordering::SeqCst)
}

/// Counts a worker in [`temp_work_running`] while it lives.
pub(crate) struct TempWorker(());

impl TempWorker {
    pub(crate) fn new() -> TempWorker {
        RUNNING.fetch_add(1, Ordering::SeqCst);
        TempWorker(())
    }
}

impl Drop for TempWorker {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A Save as copy whose window has closed and that has written nothing for this long is
/// cut.
pub const SAVE_STALL: Duration = Duration::from_secs(5);
/// A cut copy still blocked (in a call to a disk that hangs) after this long no longer
/// holds the helper.
const SAVE_CUT_WAIT: Duration = Duration::from_secs(1);

/// What the helper does about one Save as copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SaveStep {
    /// It goes on; the helper stays for it.
    Wait,
    /// Cut it: its window has closed and it has written nothing for [`SAVE_STALL`].
    Cut,
    /// Cut [`SAVE_CUT_WAIT`] ago and still blocked: the helper no longer waits for it.
    Release,
}

/// The step for a copy whose window has closed or not (`closed`), that last wrote a block
/// `idle` ago, and was cut `cut_for` ago (if it was). However long it takes, a copy that
/// moves on is never cut, nor one whose window is still open.
pub(crate) fn save_step(closed: bool, idle: Duration, cut_for: Option<Duration>) -> SaveStep {
    match cut_for {
        Some(d) if d >= SAVE_CUT_WAIT => SaveStep::Release,
        Some(_) => SaveStep::Wait,
        None if closed && idle >= SAVE_STALL => SaveStep::Cut,
        None => SaveStep::Wait,
    }
}

/// One Save as copy, as the helper sees it.
struct SaveWatch {
    /// Its window has closed.
    closing: Arc<AtomicBool>,
    /// When it last wrote a block (or started).
    last: Mutex<Instant>,
    /// When the helper cut it.
    cut_at: Mutex<Option<Instant>>,
}

/// The Save as copies running.
static SAVES: Mutex<Vec<Arc<SaveWatch>>> = Mutex::new(Vec::new());

/// A Save as copy, counted in [`saves_holding`] while it lives.
pub(crate) struct SaveGuard(Arc<SaveWatch>);

impl SaveGuard {
    /// A copy of the window whose close sets `closing`.
    pub(crate) fn new(closing: Arc<AtomicBool>) -> SaveGuard {
        let watch = Arc::new(SaveWatch {
            closing,
            last: Mutex::new(Instant::now()),
            cut_at: Mutex::new(None),
        });
        SAVES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Arc::clone(&watch));
        SaveGuard(watch)
    }

    /// It wrote a block (or starts now).
    pub(crate) fn progressed(&self) {
        *self.0.last.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// The helper has cut it.
    pub(crate) fn is_cut(&self) -> bool {
        self.0
            .cut_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }
}

impl Drop for SaveGuard {
    fn drop(&mut self) {
        SAVES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|w| !Arc::ptr_eq(w, &self.0));
    }
}

/// Looks at every Save as copy at `now` ([`save_step`]): cuts those to cut, and returns
/// how many still hold the helper.
pub fn saves_holding(now: Instant) -> usize {
    let saves = SAVES.lock().unwrap_or_else(PoisonError::into_inner);
    let mut holding = 0;
    for w in saves.iter() {
        let idle =
            now.saturating_duration_since(*w.last.lock().unwrap_or_else(PoisonError::into_inner));
        let mut cut_at = w.cut_at.lock().unwrap_or_else(PoisonError::into_inner);
        let cut_for = cut_at.map(|t| now.saturating_duration_since(t));
        match save_step(w.closing.load(Ordering::SeqCst), idle, cut_for) {
            SaveStep::Wait => holding += 1,
            SaveStep::Cut => {
                warn!(
                    idle_ms = idle.as_millis() as u64,
                    "a Save as copy has stalled; it is cut"
                );
                *cut_at = Some(now);
                holding += 1;
            }
            SaveStep::Release => {}
        }
    }
    holding
}

/// Whether an error may be shown as a notification, from the text of Core's settings file
/// (`[screenshots] preview_errors`, as Core's own error notifications follow it). A file
/// that cannot be read or parsed says yes: the safe side.
pub(crate) fn errors_notify(settings_text: Option<&str>) -> bool {
    match settings_text.map(snip_settings::read) {
        Some(Ok(r)) => r.settings.screenshots.preview_errors,
        _ => true,
    }
}

/// How often a notice that waits looks whether the session is still locked.
const LOCK_LOOK: Duration = Duration::from_secs(2);

/// Waits while the session is locked, as Windows shows notifications on the lock screen.
/// Whether it is known to be unlocked: only then may a notice go to Windows. `lock` asks
/// Windows ([`snip_win::session_lock`]), `pause` waits between two looks.
fn unlocked(lock: impl Fn() -> Option<bool>, mut pause: impl FnMut(Duration)) -> bool {
    loop {
        match lock() {
            Some(true) => pause(LOCK_LOOK),
            known => return known.is_some(),
        }
    }
}

/// The Save as of a window that has closed did not write `to`: a Windows notification
/// says so with the file's name, as Facet's other messages do, once the session is not
/// locked; when it cannot be shown, the log does. On a thread of its own, counted in [`notices_open`] from this call, so a caller still holding
/// its [`SaveGuard`] never lets the helper end in between.
pub(crate) fn say_not_saved(to: &Path) {
    let text = crate::link::settings_path().and_then(|p| std::fs::read_to_string(p).ok());
    if !errors_notify(text.as_deref()) {
        warn!("clip: save failed, error notifications disabled");
        return;
    }
    static NEXT: AtomicU32 = AtomicU32::new(0);
    NOTICES.fetch_add(1, Ordering::SeqCst);
    // The name alone: the folder says more about the user than the message needs.
    let message = to
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tag = format!(
        "video-save-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let spawned = std::thread::Builder::new()
        .name("facet-clip-not-saved".into())
        .spawn(move || {
            let xml = toast_xml(&ToastText {
                launch: "",
                title: super::SAVE_FAILED,
                message: &message,
                image: None,
                buttons: &[],
            });
            let last = || unlocked(snip_win::session_lock, std::thread::sleep);
            let given = Toasts::start().and_then(|t| {
                t.show_kept(&xml, &tag, last, None)
                    .map(|shown| shown.is_some())
            });
            match given {
                Ok(true) => info!("clip: told by a notification that a Save as failed"),
                Ok(false) => warn!("clip: save failed, the session may be locked"),
                Err(_) => warn!("clip: save failed, notification unavailable"),
            }
            NOTICES.fetch_sub(1, Ordering::SeqCst);
        });
    if let Err(e) = spawned {
        warn!(
            code = e.raw_os_error(),
            "clip: save failed, no notification thread"
        );
        NOTICES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The size of one block of a Save as copy: between two, the copy tells its progress and
/// asks whether to stop.
const COPY_BLOCK: usize = 256 * 1024;

/// Temporary file path beside `to` for a Save as copy, bounded below Windows' `MAX_PATH`
/// while remaining recognizable to [`temp_owner`].
pub(super) fn save_temp_path(to: &Path) -> std::path::PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = to
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.is_empty() && name.len() <= 64 && !name.starts_with('~') {
        let candidate = to.with_file_name(format!("~{name}.{pid}-{n}.facet-tmp"));
        if candidate.as_os_str().len() <= 240 {
            return candidate;
        }
    }
    // Not the name snip-media falls back to: both count for themselves.
    to.with_file_name(format!("~facet-copy.{pid}-{n}.facet-tmp"))
}

/// Save as from `src` to `to` through a temporary file in `to`'s folder, so a failed or
/// cut copy leaves nothing half-written: in blocks, each told to `progressed`, stopping when
/// `cut` says so; then synced and moved over `to` (the dialog asked before replacing a
/// file). True once `to` is written.
pub(crate) fn copy_through_temp(
    src: &mut dyn Read,
    destination: snip_media::Destination<'_>,
    cut: &dyn Fn() -> bool,
    progressed: &dyn Fn(),
) -> bool {
    let to = destination.path();
    let (temp, file) = match snip_media::reserve_temporary(|| save_temp_path(to)) {
        Ok(reserved) => reserved,
        Err(e) => {
            warn!(
                code = e.raw_os_error(),
                "clip: cannot create temporary copy"
            );
            return false;
        }
    };
    let done = write_blocks(src, file, cut, progressed).and_then(|()| destination.place(&temp));
    if let Err(e) = &done {
        warn!(code = e.raw_os_error(), "clip: cannot save copy");
        let _ = std::fs::remove_file(&temp);
    }
    done.is_ok()
}

fn write_blocks(
    src: &mut dyn Read,
    mut out: std::fs::File,
    cut: &dyn Fn() -> bool,
    progressed: &dyn Fn(),
) -> std::io::Result<()> {
    let mut buf = vec![0u8; COPY_BLOCK];
    loop {
        if cut() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "cut short: it stalled after its window closed",
            ));
        }
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        out.write_all(buf.get(..n).unwrap_or_default())?;
        progressed();
    }
    out.sync_all()
}

/// The process whose temporary `file_name` is, when it is one of Facet's:
/// `~<name>.<pid>-<n>.facet-tmp` (a remux, a GIF export, a save), `~<name>.<pid>.facet-tmp`
/// (a Save as copy), `~<name>.<pid>-<n>.facet-trim` (a trim).
pub(crate) fn temp_owner(file_name: &str) -> Option<u32> {
    let rest = file_name.strip_prefix('~')?;
    let (stem, trim) = match rest.strip_suffix(".facet-trim") {
        Some(stem) => (stem, true),
        None => (rest.strip_suffix(".facet-tmp")?, false),
    };
    let (name, tail) = stem.rsplit_once('.')?;
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let pid = match tail.split_once('-') {
        Some((pid, n)) if number(n) => pid,
        None if !trim => tail,
        _ => return None,
    };
    if name.is_empty() || !number(pid) {
        return None;
    }
    pid.parse().ok()
}

/// How long a temporary has gone unwritten before the sweep takes it for a leftover. Its
/// process id is this PC's: on a folder another PC uses too (a share), a process of that
/// PC with the same id may be writing it, and a file being written is never this old.
const LEFTOVER_AGE: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

/// Removes from `folder` the temporaries left by a process of Facet's known to have ended
/// (`ended` tells; killed or crashed during a remux, a trim or an export) and last written
/// more than [`LEFTOVER_AGE`] ago. Returns how many went.
pub fn sweep_leftovers(folder: &Path, ended: &dyn Fn(u32) -> bool) -> usize {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        let Some(pid) = temp_owner(&name.to_string_lossy()) else {
            continue;
        };
        let is_file = entry.file_type().is_ok_and(|t| t.is_file());
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= LEFTOVER_AGE));
        if is_file && old && ended(pid) && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    /// A failed save's notice waits for the unlock, and does not go to Windows while Windows
    /// does not say whether the session is locked.
    #[test]
    fn a_save_failure_waits_for_the_unlock() {
        let waited = |answers: &[Option<bool>], then: Option<bool>| {
            let looks = std::cell::Cell::new(0);
            let mut waited = Duration::ZERO;
            let lock = || {
                let n = looks.replace(looks.get() + 1);
                answers.get(n).copied().unwrap_or(then)
            };
            (unlocked(lock, |d| waited += d), waited)
        };
        assert_eq!(waited(&[], Some(false)), (true, Duration::ZERO));
        let long = (true, LOCK_LOOK * 100);
        assert_eq!(waited(&[Some(true); 100], Some(false)), long);
        assert_eq!(waited(&[], None), (false, Duration::ZERO));
        assert_eq!(waited(&[Some(true)], None), (false, LOCK_LOOK));
    }

    #[test]
    fn a_save_failure_notifies_by_preview_errors_and_when_unreadable() {
        assert!(errors_notify(Some(
            "[screenshots]
preview_errors = true
"
        )));
        assert!(!errors_notify(Some(
            "[screenshots]
preview_errors = false
"
        )));
        assert!(errors_notify(None));
        assert!(errors_notify(Some(
            "[screenshots
not toml = = ="
        )));
    }

    /// A source that gives `left` bytes, 64 KiB at a time, as a slow disk would; `cut` is
    /// set after its first read (the window closed and the helper's wait ran out).
    struct Slow<'a> {
        left: usize,
        cut: Option<&'a AtomicBool>,
    }

    impl Read for Slow<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.left).min(64 * 1024);
            buf.iter_mut().take(n).for_each(|b| *b = 7);
            self.left -= n;
            if let Some(c) = self.cut {
                c.store(true, Ordering::SeqCst);
            }
            Ok(n)
        }
    }

    fn files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .map(|d| {
                d.filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Only Facet's temporaries of processes that no longer run go, and only once they
    /// have not been written for hours: one of another PC on a shared folder is in use.
    #[test]
    fn leftovers_of_ended_processes_are_swept() {
        assert_eq!(
            temp_owner("~Screen Recording 1.mp4.4242-0.facet-tmp"),
            Some(4242)
        );
        assert_eq!(temp_owner("~Recording.mp4.17.facet-tmp"), Some(17));
        assert_eq!(temp_owner("~a (trimmed).mp4.99-3.facet-trim"), Some(99));
        assert_eq!(temp_owner("~facet.4242-0.facet-tmp"), Some(4242));
        assert_eq!(temp_owner("~facet-copy.7-0.facet-tmp"), Some(7));
        assert_eq!(temp_owner("~facet.99-3.facet-trim"), Some(99));
        assert_eq!(temp_owner("Screen Recording 1.mp4"), None);
        assert_eq!(temp_owner("~notes.facet-tmp"), None);
        let deep_dir = format!(
            r"D:\{}\{}\{}",
            "a".repeat(68),
            "b".repeat(68),
            "c".repeat(68)
        );
        let deep = Path::new(&deep_dir).join("Screen Recording 2026-12-25 123456.mp4");
        let temp = save_temp_path(&deep);
        assert!(temp.as_os_str().len() < 260, "{}", temp.display());
        assert_eq!(
            temp_owner(&temp.file_name().unwrap_or_default().to_string_lossy()),
            Some(std::process::id())
        );
        let dir = TestDir::new("sweep");
        let long_ago = std::time::SystemTime::now() - LEFTOVER_AGE * 2;
        for name in [
            "clip.mp4",
            "~clip.mp4.11-0.facet-tmp",
            "~clip (trimmed).mp4.11-1.facet-trim",
            "~clip.mp4.11-backup.facet-tmp",
            "~clip.mp4.11-.facet-trim",
            "~clip.mp4.11-2-old.facet-tmp",
            "~clip.mp4.+11-2.facet-tmp",
            "~clip.mp4.11.facet-trim",
            "~.11-2.facet-tmp",
            "~clip.mp4.22-0.facet-tmp",
            "~clip.mp4.33-0.facet-tmp",
        ] {
            let file = std::fs::File::create(dir.join(name));
            assert!(
                file.as_ref()
                    .is_ok_and(|mut f| std::io::Write::write_all(&mut f, b"x").is_ok())
            );
            // 33's is being written: on another PC sharing the folder, say.
            if !name.contains(".33-") {
                assert!(file.is_ok_and(|f| f.set_modified(long_ago).is_ok()));
            }
        }
        // Process 22 still runs (or cannot be told); 33 has ended here.
        assert_eq!(sweep_leftovers(&dir, &|pid| pid != 22), 2);
        let mut left = files(&dir);
        left.sort();
        assert_eq!(
            left,
            [
                "clip.mp4",
                "~.11-2.facet-tmp",
                "~clip.mp4.+11-2.facet-tmp",
                "~clip.mp4.11-.facet-trim",
                "~clip.mp4.11-2-old.facet-tmp",
                "~clip.mp4.11-backup.facet-tmp",
                "~clip.mp4.11.facet-trim",
                "~clip.mp4.22-0.facet-tmp",
                "~clip.mp4.33-0.facet-tmp"
            ]
        );
    }

    /// The ruling on a Save as whose window closes: it goes on however long it takes while
    /// it moves; only one that has written nothing for 5 s with its window closed is cut; a
    /// cut one still blocked a second later no longer holds the helper.
    #[test]
    fn a_save_as_is_cut_only_when_it_stalls_after_its_window_closed() {
        let s = Duration::from_secs;
        // Its window open: never cut, even stalled.
        assert_eq!(save_step(false, s(60), None), SaveStep::Wait);
        // Closed and moving (a slow USB stick), long after the close: goes on.
        assert_eq!(
            save_step(true, Duration::from_millis(900), None),
            SaveStep::Wait
        );
        assert_eq!(
            save_step(true, SAVE_STALL - Duration::from_millis(1), None),
            SaveStep::Wait
        );
        // Closed and stalled: cut.
        assert_eq!(save_step(true, SAVE_STALL, None), SaveStep::Cut);
        // Cut: waited for a moment to remove its temporary, then let go.
        assert_eq!(save_step(true, s(9), Some(Duration::ZERO)), SaveStep::Wait);
        assert_eq!(
            save_step(true, s(9), Some(SAVE_CUT_WAIT)),
            SaveStep::Release
        );
    }

    #[test]
    fn occupied_video_temporaries_survive_a_copy() -> std::io::Result<()> {
        let dir = TestDir::new("copy-collision");
        for name in ["clip.mp4".to_owned(), format!("{}.mp4", "v".repeat(70))] {
            let to = dir.join(name);
            let sample = save_temp_path(&to);
            let text = sample.to_string_lossy();
            let (prefix, tail) = text
                .trim_end_matches(".facet-tmp")
                .rsplit_once('-')
                .ok_or(std::io::ErrorKind::InvalidData)?;
            let n = tail.parse::<u32>().map_err(std::io::Error::other)?;
            let occupied = format!("{prefix}-{}.facet-tmp", n + 1);
            std::fs::write(&occupied, b"someone else")?;
            assert!(copy_through_temp(
                &mut &b"video"[..],
                snip_media::Destination::checked(&to)?,
                &|| false,
                &|| {}
            ));
            assert_eq!(std::fs::read(&to)?, b"video");
            assert_eq!(std::fs::read(occupied)?, b"someone else");
        }
        Ok(())
    }

    #[test]
    fn windows_review_save_as_preserves_a_late_arrival() {
        let dir = TestDir::new("save-late");
        let to = dir.join("Recording.mp4");
        let mut bytes = &b"new"[..];
        let saved = copy_through_temp(
            &mut bytes,
            snip_media::Destination::checked(&to).unwrap(),
            &|| false,
            &|| {
                std::fs::write(&to, b"later").unwrap();
            },
        );
        assert!(!saved);
        assert_eq!(std::fs::read(&to).unwrap(), b"later");
        assert!(copy_through_temp(
            &mut &b"confirmed"[..],
            snip_media::Destination::checked(&to).unwrap(),
            &|| false,
            &|| {}
        ));
        assert_eq!(std::fs::read(&to).unwrap(), b"confirmed");
    }

    /// A Save as copy cut short leaves neither its temporary nor a part
    /// of the file; one not cut writes the file whole, and nothing else.
    #[test]
    fn a_save_as_cut_short_leaves_no_temporary() {
        let dir = TestDir::new("save-as");
        let to = dir.join("Recording.mp4");
        let cut = AtomicBool::new(false);
        let mut slow = Slow {
            left: 4 << 20,
            cut: Some(&cut),
        };
        let saved = copy_through_temp(
            &mut slow,
            snip_media::Destination::checked(&to).unwrap(),
            &|| cut.load(Ordering::SeqCst),
            &|| {},
        );
        assert!(!saved);
        assert_eq!(files(&dir), Vec::<String>::new());
        let mut whole = Slow {
            left: 100_000,
            cut: None,
        };
        let blocks = std::cell::Cell::new(0);
        let progressed = || blocks.set(blocks.get() + 1);
        assert!(copy_through_temp(
            &mut whole,
            snip_media::Destination::checked(&to).unwrap(),
            &|| false,
            &progressed
        ));
        assert!(blocks.get() >= 2, "each block is told");
        assert_eq!(files(&dir), ["Recording.mp4"]);
        assert_eq!(std::fs::metadata(&to).map(|m| m.len()).ok(), Some(100_000));
    }
}
