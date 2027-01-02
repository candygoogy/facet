//! Copy, Save as, the folder and Delete.

use super::*;

/// How a Delete's work on the file ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeleteEnd {
    /// The clip is gone: in the Recycle Bin, or deleted for good once the user said so.
    Gone,
    /// The Recycle Bin cannot take the clip (turned off for its drive, or the clip too big
    /// for it): nothing was deleted, and the window asks before deleting it for good.
    NoRecycleBin,
    /// Not deleted for another reason, such as the file being in use.
    Failed,
}

/// Deletes a file for good (`std::fs::remove_file`, or a test's fake).
pub(crate) type RemoveFile<'a> = &'a dyn Fn(&Path) -> std::io::Result<()>;

/// Removes the file at `path` for good, through `remove`, its players let go already.
pub(crate) fn delete_for_good(path: &Path, remove: RemoveFile<'_>) -> DeleteEnd {
    match remove(path) {
        Ok(()) => {
            info!("clip: deleted for good");
            DeleteEnd::Gone
        }
        Err(e) => {
            warn!("clip: cannot delete the clip: {e}");
            DeleteEnd::Failed
        }
    }
}

/// Deletes the clip at `path`, off the window's thread: `release` lets go of the file first
/// (the players' drops, which wait for their threads), then `recycle` moves it to the
/// Recycle Bin. Where the Recycle Bin cannot take it, `for_good` removes it when the user
/// has already said Delete to that in this window; otherwise nothing is deleted and the
/// window asks.
pub(crate) fn delete_clip(
    path: &Path,
    release: impl FnOnce(),
    recycle: &dyn Fn(&Path) -> Result<(), RecycleError>,
    for_good: Option<RemoveFile<'_>>,
) -> DeleteEnd {
    release();
    match recycle(path) {
        Ok(()) => {
            info!("clip: moved to the Recycle Bin");
            DeleteEnd::Gone
        }
        Err(RecycleError::NoRecycleBin) => {
            info!("clip: the Recycle Bin cannot take the clip");
            match for_good {
                Some(remove) => delete_for_good(path, remove),
                None => DeleteEnd::NoRecycleBin,
            }
        }
        Err(RecycleError::Failed(e)) => {
            warn!("clip: cannot move the clip to the Recycle Bin: {e}");
            DeleteEnd::Failed
        }
    }
}

/// Drops `value` on a thread of its own, so the window's thread never waits for it: a
/// player, whose drop joins its Media Foundation thread (as the helper ends its recorder).
pub(super) fn drop_elsewhere<T: Send + 'static>(name: &str, value: T) {
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || drop(value));
    if let Err(e) = spawned {
        // The value went with the closure, dropped here.
        warn!("clip: no thread for {name} ({e}); dropped here");
    }
}

// Dropping the picker job cancels a copy but cannot interrupt a blocked file read.
// Report from the worker even if it is cancelled before starting or unwinds.
struct ShareRead(Sender<Done>, Wake);

impl Drop for ShareRead {
    fn drop(&mut self) {
        let _ = self.0.send(Done::ShareRead);
        (self.1)();
    }
}

impl State {
    /// Runs `job` on a worker that reports back; false when no thread started.
    pub(super) fn spawn(&self, name: &str, job: impl FnOnce() -> Done + Send + 'static) -> bool {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let _ = tx.send(job());
                wake();
            });
        if let Err(e) = &spawned {
            warn!("clip: no thread for {name}: {e}");
        }
        spawned.is_ok()
    }

    /// A fragmented clip is being remuxed in place, or a window shown at the Stop waits for
    /// its clip: the file is not whole yet.
    pub(super) fn preparing(&self) -> bool {
        self.not_ready
            || self.loading && self.bar_state.busy.is_some()
            || self.external.is_some() && self.player.is_none()
    }

    pub(super) fn copy(&mut self) {
        if self.preparing() {
            return;
        }
        self.copy_file(self.path.clone(), ClipTicket::now());
    }

    /// Puts `path` on the clipboard as a file, its copy asked for at `ticket`; the toast says
    /// how it went; nothing when something copied since stays.
    pub(super) fn copy_file(&mut self, path: PathBuf, ticket: ClipTicket) {
        let trim = self.opening_trim.clone();
        let _ = self.spawn("facet-clip-copy", move || {
            let _trim = trim;
            copy_to_clipboard(path, |paths| snip_output::copy_files_asked(paths, ticket))
        });
    }

    pub(super) fn share_ready(&self) -> bool {
        !self.closed
            && !self.loading
            && !self.preparing()
            && self.player.is_some()
            && !self.saving
            && !self.deleting
            && self.trim.is_none()
            && !self.trim_running()
            && !self.gif_open()
            && !self.gif_asking()
            && !self.delete_ask.asking()
    }

    pub(super) fn share(&mut self) {
        use snip_win::share::{FAILED, Prepared};
        if self.polling_share || self.sharing.as_ref().is_some_and(|job| !job.can_restart()) {
            return;
        }
        if !self.share_ready() {
            self.show_toast(ToastKind::Problem, FAILED);
            return;
        }
        let Some(data) = crate::link::data_dir() else {
            self.show_toast(ToastKind::Problem, FAILED);
            return;
        };
        let folder = snip_ipc::temporary_recordings_folder(&data);
        let path = self.path.clone();
        let guard = self.external.clone();
        self.sharing = None;
        self.start_share(move |cancelled| {
            let _guard = guard;
            Prepared::clip(&folder, &path, cancelled)
        });
    }

    pub(super) fn start_share(
        &mut self,
        prepare: impl FnOnce(&dyn Fn() -> bool) -> Result<snip_win::share::Prepared, WinError>
        + Send
        + 'static,
    ) {
        use snip_win::share::{FAILED, Job, PREPARING};
        let worker = TempWorker::new();
        let read = ShareRead(self.tx.clone(), self.wake.clone());
        self.share_reads += 1;
        match Job::start(self.wake.clone(), move |cancelled| {
            let _worker = worker;
            let _read = read;
            prepare(cancelled)
        }) {
            Ok(job) => {
                self.sharing = Some(job);
                self.relayout_bar();
                self.show_toast(ToastKind::Note, PREPARING);
            }
            Err(_) => self.show_toast(ToastKind::Problem, FAILED),
        }
    }

    pub(super) fn save_as(&mut self) {
        // One dialog at a time (the keys may come before the dialog disables the window).
        if self.saving || self.preparing() {
            return;
        }
        let path = self.path.clone();
        // The clip's own name, as the GIF's Export suggests it.
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(SUGGESTED_NAME)
            .to_owned();
        let owner = self.hwnd.0 as isize;
        let guard = self.external.clone();
        let beside = || path.parent().map(Path::to_path_buf).unwrap_or_default();
        let (folder, name) = if guard.is_some() {
            (beside(), format!("{name} - Copy"))
        } else {
            (
                snip_win::recordings_folder(&crate::link::settings().recording.folder)
                    .unwrap_or_else(|_| beside()),
                name,
            )
        };
        // The dialog runs on its own thread (owned by this window, which it disables), so
        // the loop goes on: a recording's bar and this window keep painting. The window may
        // close while the copy runs: the copy goes on to its end and the helper stays for
        // it; only a copy that stalls then is cut. One that fails after its window closed
        // says so in a Windows notification.
        // Counted from here: the window cannot close while its dialog is open, and once the
        // dialog is gone the copy is under way.
        let save = SaveGuard::new(Arc::clone(&self.closing));
        let closing = Arc::clone(&self.closing);
        self.saving = true;
        self.relayout_bar();
        self.saving = self.spawn("facet-clip-save", move || {
            let Some(to) = snip_output::save_video_dialog(owner, &name, &folder) else {
                drop(save);
                return Done::Saved(None);
            };
            save.progressed();
            let saved = copy_clip(&path, &to, guard.is_some(), &|| save.is_cut(), &|| {
                save.progressed()
            });
            drop(guard);
            if !saved && closing.load(Ordering::SeqCst) {
                say_not_saved(&to);
            }
            drop(save);
            Done::Saved(Some(saved))
        });
        if !self.saving {
            self.relayout_bar();
        }
    }

    pub(super) fn open_folder(&mut self) {
        if self.external.is_some() && self.player.is_none() {
            return;
        }
        let path = self.path.clone();
        let _ = self.spawn("facet-clip-folder", move || {
            let r = snip_win::show_in_folder(&path);
            if let Err(e) = &r {
                warn!("clip: cannot open the folder: {e}");
            }
            Done::Folder(r.is_ok())
        });
    }

    /// Delete shows disabled: the file is being prepared or opened, saved elsewhere, copied
    /// for Share, or deleted already.
    pub(super) fn delete_disabled(&self) -> bool {
        self.external.is_some()
            || self.preparing()
            || self.loading
            || self.saving
            || self.deleting
            || self.share_reads != 0
    }

    /// Delete waits: as [`Self::delete_disabled`], or work in this window still reads the
    /// file (trim mode and its trim, the GIF panel and its export). Their buttons and keys
    /// cover Delete's meanwhile, so it is not cancelling them.
    fn delete_held(&self) -> bool {
        self.delete_disabled()
            || self.polling_share
            || self.closed
            || self.trim.is_some()
            || self.trim_job.is_some()
            || self.strip_job.is_some()
            || self.gif.panel.is_some()
            || self.delete_ask.asking()
    }

    /// Delete: the players let go of the file, then a worker moves it to the Recycle Bin and
    /// reports back ([`Self::deleted`]). Never deleted for good unasked: where the Recycle
    /// Bin cannot take the file, the window asks first, as File Explorer does. A temporary
    /// clip has none ([`offered`]).
    pub(super) fn delete(&mut self, now: Instant) {
        if self.delete_held() {
            info!("clip: Delete waits for the work on the file");
            return;
        }
        let resume = Resume {
            frame: self.position,
            playing: self.playing,
        };
        // The frame shown stays while the file is moved (and, should it stay, until the
        // player opened again shows its own).
        let player = self.player.take();
        self.stop_strip();
        if self.playing {
            self.playing = false;
            self.glyphs.set(ControlId::ClipPlay, PLAY_ICON, now);
        }
        self.deleting = true;
        self.relayout_bar();
        let path = self.path.clone();
        // Said yes to deleting for good earlier in this window (a removal that failed then):
        // not asked again.
        let for_good = self.delete_ask.said_delete();
        let spawned = self.spawn("facet-clip-delete", move || {
            let release = move || {
                drop(player);
            };
            let remove = |p: &Path| std::fs::remove_file(p);
            let end = delete_clip(
                &path,
                release,
                &snip_win::recycle_file,
                for_good.then_some(&remove as RemoveFile<'_>),
            );
            Done::Deleted(end, resume)
        });
        if !spawned {
            self.deleted(DeleteEnd::Failed, resume, now);
        }
    }

    /// The question's answer: Delete (`for_good`) removes the clip on a worker, its player
    /// still let go, and reports back as a move does; Cancel opens the clip again where it
    /// was.
    pub(super) fn delete_answered(&mut self, for_good: bool, resume: Resume, now: Instant) {
        if !for_good {
            self.reopen(resume);
            return;
        }
        let path = self.path.clone();
        let spawned = self.spawn("facet-clip-delete", move || {
            let remove = |p: &Path| std::fs::remove_file(p);
            Done::Deleted(delete_for_good(&path, &remove), resume)
        });
        if !spawned {
            self.deleted(DeleteEnd::Failed, resume, now);
        }
    }

    /// The work on the file for Delete has ended as `end`.
    pub(super) fn deleted(&mut self, end: DeleteEnd, resume: Resume, now: Instant) {
        if self.closed {
            self.deleting = false;
            return;
        }
        match end {
            DeleteEnd::Gone => {
                self.deleting = false;
                self.close();
            }
            // Delete stays disabled, and the player let go, while the question shows.
            DeleteEnd::NoRecycleBin => self.ask_delete_for_good(resume, now),
            DeleteEnd::Failed => {
                self.show_toast(ToastKind::Problem, DELETE_FAILED);
                self.reopen(resume);
            }
        }
    }

    fn reopen(&mut self, resume: Resume) {
        self.deleting = false;
        let shown = self.shown_image;
        self.images.retain(|(k, _)| Some(*k) == shown);
        // Delete stays disabled while the player opens again; it plays on if it
        // played.
        self.load(Some(resume));
        self.relayout_bar();
    }
}

pub(super) fn copy_to_clipboard(
    path: PathBuf,
    publish: impl FnOnce(&[PathBuf]) -> Result<(), ClipError>,
) -> Done {
    // CF_HDROP accepts even a missing path and would replace a usable clipboard.
    if !path.is_file() {
        return Done::Missing;
    }
    let r = publish(&[path]);
    if let Err(e) = &r {
        warn!("clip: cannot copy the file: {e}");
    }
    Done::Copied(r)
}

/// A different name can refer to the same file. Refuse an unreadable
/// destination too, since we cannot establish that it is safe to replace.
pub(super) fn separate_destination(src: &Path, to: &Path) -> bool {
    let target = match std::fs::File::open(to) {
        Ok(file) => file,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let Ok(source) = std::fs::File::open(src) else {
        return false;
    };
    matches!(crate::clip_file::same_file(&source, &target), Ok(false))
}

/// Save as: the clip copied to `to` as it is (no re-encode), through a temporary file in
/// the same folder, so a failed or cut copy (`cut`) leaves nothing half-written; each block
/// is told to `progressed`. Saving onto itself is done already.
pub(super) fn copy_clip(
    from: &Path,
    to: &Path,
    external: bool,
    cut: &dyn Fn() -> bool,
    progressed: &dyn Fn(),
) -> bool {
    let Ok(destination) = snip_media::Destination::checked(to) else {
        return false;
    };
    if external && !separate_destination(from, to) {
        return false;
    }
    let same = match (std::fs::canonicalize(from), std::fs::canonicalize(to)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if same {
        return true;
    }
    match std::fs::File::open(from) {
        Ok(mut src) => copy_through_temp(&mut src, destination, cut, progressed),
        Err(e) => {
            warn!(code = e.raw_os_error(), "clip: cannot read source for save");
            false
        }
    }
}
