//! Trim mode of the clip window the pure parts (keys, handles,
//! readouts, the strip's frames, the layout's motion, the trimmed copy's name and its
//! placing, the trim job), and the window's trim mode and trim strip.

use super::*;

use std::sync::atomic::AtomicU32;

use snip_media::move_new;

/// Trim mode's own keys: Enter applies, Esc cancels (both once per press, without Ctrl),
/// only while `trimming`.
pub fn trim_key(vk: u16, ctrl: bool, trimming: bool, repeat: bool) -> Option<ClipAction> {
    if !trimming || ctrl || repeat {
        return None;
    }
    match vk {
        v if v == VK_RETURN.0 => Some(ClipAction::TrimApply),
        v if v == VK_ESCAPE.0 => Some(ClipAction::TrimCancel),
        _ => None,
    }
}

/// The fewest frames a trim keeps at `fps`: the first count that lasts [`TOO_SHORT`] from
/// any frame (shorter trims are refused).
pub fn min_kept_frames(fps: u8) -> u64 {
    let fps = fps.max(1);
    (1..=u64::from(fps))
        .find(|&k| time_of(k, fps) >= TOO_SHORT)
        .unwrap_or(u64::from(fps))
}

/// The kept range `range` of a clip of `frames` frames after its handle `handle` moved to
/// `frame`: held inside the clip and at least `min_kept` frames long (the whole clip when
/// it is shorter). Only that handle's end moves.
pub fn drag_trim(
    range: TrimRange,
    handle: ControlId,
    frame: u64,
    frames: u64,
    min_kept: u64,
) -> TrimRange {
    let last = frames.saturating_sub(1);
    let room = min_kept.max(1) - 1;
    match handle {
        ControlId::TrimStart => TrimRange {
            first: frame.min(range.last.saturating_sub(room)),
            last: range.last,
        },
        ControlId::TrimEnd => TrimRange {
            first: range.first,
            last: frame.max(range.first.saturating_add(room)).min(last),
        },
        _ => range,
    }
}

/// When frame `frame` at `fps` starts, to the nearest millisecond.
pub fn exact_ms(frame: u64, fps: u8) -> u64 {
    ticks_to_ms(time_of(frame, fps))
}

fn ticks_to_ms(t: snip_media::Ticks) -> u64 {
    let per_ms = TICKS_PER_SECOND / 1000;
    u64::try_from((t + per_ms / 2) / per_ms).unwrap_or(0)
}

/// The readouts over the handles: the first and last kept frames' times to the millisecond
/// and their numbers ("0:07.567", "frame 454").
pub fn trim_readouts(range: TrimRange, fps: u8) -> [(String, String); 2] {
    [range.first, range.last].map(|f| (format_exact(exact_ms(f, fps)), format!("frame {f}")))
}

/// What `range` keeps at `fps`: its length to the millisecond, and its frames.
pub fn kept_of(range: TrimRange, fps: u8) -> (u64, u64) {
    let span = time_of(range.last.saturating_add(1), fps).saturating_sub(time_of(range.first, fps));
    (
        ticks_to_ms(span),
        range.last.saturating_sub(range.first).saturating_add(1),
    )
}

/// The frames the trim strip shows for a clip of `frames` frames: the middle of each of
/// its [`STRIP_CELLS`] parts.
pub fn strip_frames(frames: u64) -> [u64; STRIP_CELLS] {
    let n = STRIP_CELLS as u64;
    std::array::from_fn(|i| ((2 * i as u64 + 1) * frames / (2 * n)).min(frames.saturating_sub(1)))
}

/// Where the trimmed copy of `original` goes: beside it, " (trimmed)" before the extension,
/// numbered when `exists` says the name is taken.
pub fn trimmed_path_with(original: &Path, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let dir = original.parent().unwrap_or(Path::new(""));
    let name = trimmed_name(&original.file_name().unwrap_or_default().to_string_lossy());
    clip_copy_path(dir, original, &name, exists)
}

/// Keep the extension, trim marker and number. The extended Windows path
/// prefix lifts the limit on the whole path, not on a single file name.
fn clip_copy_path(
    dir: &Path,
    original: &Path,
    name: &str,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    const LIMIT: usize = 255;
    // UTF-8 bytes bound UTF-16 units from above, even with the longest
    // counter that unique_path can append.
    if name.len() + " (4294967295)".len() <= LIMIT {
        return unique_path(dir, name, exists);
    }
    let stem = original.file_stem().unwrap_or_default().to_string_lossy();
    let fit = |candidate: &Path| {
        let file = candidate.file_name().unwrap_or_default().to_string_lossy();
        let Some(suffix) = file.strip_prefix(stem.as_ref()) else {
            return candidate.to_owned();
        };
        let mut budget = LIMIT.saturating_sub(suffix.encode_utf16().count());
        for (i, c) in stem.char_indices() {
            let Some(left) = budget.checked_sub(c.len_utf16()) else {
                return dir.join(format!("{}{suffix}", &stem[..i]));
            };
            budget = left;
        }
        candidate.to_owned()
    };
    // Test the same shortened name that we will actually try to create.
    fit(&unique_path(dir, name, |p| exists(&fit(p))))
}

/// [`trimmed_path_with`] on the disk.
pub fn trimmed_path(original: &Path) -> PathBuf {
    trimmed_path_with(original, Path::exists)
}

/// The clip bar's text while a trim runs.
pub fn trimming_text(percent: u32) -> String {
    TRIMMING.replace("{0}", &percent.to_string())
}

/// How long the strip's frames take to fade in ([`FAST_EASE`]).
pub(super) const STRIP_FADE: Duration = FAST_EASE;

/// How far trim mode's layout is from the clip's (0.0) to the strip's (1.0) at `now`: it
/// moves as a flyout slides (167 ms decelerate in, 167 ms accelerate out; the flyouts'
/// opening), at once with animations off. The slide, not the opacity: a
/// layout moves, and only fades go out evenly.
pub fn trim_progress(p: &Presence, now: Instant) -> f32 {
    match p.at(now) {
        Some(a) => a.slide.clamp(0.0, 1.0),
        None if p.shown() => 1.0,
        None => 0.0,
    }
}

/// [`drag_trim`], or `None` while a trim runs (`running`): the handles are locked then, so
/// what shows is the range being written.
pub fn handle_target(
    range: TrimRange,
    running: bool,
    handle: ControlId,
    frame: u64,
    frames: u64,
    min_kept: u64,
) -> Option<TrimRange> {
    (!running).then(|| drag_trim(range, handle, frame, frames, min_kept))
}

/// The frame a click or a drag at `x` on timeline `t` (of `frames` frames) seeks to, held
/// inside `span` (the kept part in trim mode, else the clip). The timeline's tooltip
/// names the same frame.
pub fn seek_frame_at(t: &TimelineBar, x: i32, frames: u64, span: (u64, u64)) -> u64 {
    t.frame_at(x, frames).clamp(span.0, span.1.max(span.0))
}

/// Whether a clip of `frames` frames at `fps` is too short for any trim to keep.
pub fn too_short_to_trim(frames: u64, fps: u8) -> bool {
    frames < min_kept_frames(fps)
}

/// Apply is held (disabled) or not (`held`): a clip too short to trim.
pub fn hold_apply(bar: &mut Bar, held: bool) {
    for c in &mut bar.controls {
        if c.id == ControlId::TrimApply {
            if held {
                c.state = ControlState::Disabled;
            } else if c.state == ControlState::Disabled {
                c.state = ControlState::Normal;
            }
        }
    }
}

/// Whether an Apply asked for at `ticket` starts a trim now, given the trim job there is
/// (`Some(cancelled)`) or none. It waits in `queued`, with its ticket, while a cancelled trim
/// winds down; while one runs it does nothing.
pub fn apply_now(job: Option<bool>, ticket: ClipTicket, queued: &mut Option<ClipTicket>) -> bool {
    if job == Some(true) {
        *queued = Some(ticket);
    }
    job.is_none()
}

/// What takes the focus before the clip bar: the timeline's thumb with a clip loaded
/// (`loaded`); in trim mode its handles, none while a trim runs (they are locked).
pub fn focus_lead_for(trimming: bool, running: bool, loaded: bool) -> &'static [ControlId] {
    match (trimming, running) {
        (true, false) => &[ControlId::TrimStart, ControlId::TrimEnd],
        (true, true) => &[],
        (false, _) if loaded => &[ControlId::ClipTimeline],
        (false, _) => &[],
    }
}

/// Where the focus goes as trim mode opens: on the start handle from the keyboard
/// (`from_keys`), nowhere from the mouse.
pub fn entry_focus(from_keys: bool) -> Option<ControlId> {
    from_keys.then_some(ControlId::TrimStart)
}

/// Temporary file path beside `src` for a trim job, bounded below Windows' `MAX_PATH` while
/// remaining recognizable to [`super::temp_work::temp_owner`].
fn trim_temp_path(src: &Path) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = src
        .file_name()
        .map(|f| trimmed_name(&f.to_string_lossy()))
        .unwrap_or_default();
    if !name.is_empty() && name.len() <= 64 && !name.starts_with('~') {
        let candidate = src.with_file_name(format!("~{name}.{pid}-{n}.facet-trim"));
        if candidate.as_os_str().len() <= 240 {
            return candidate;
        }
    }
    src.with_file_name(format!("~facet.{pid}-{n}.facet-trim"))
}

fn trim_feedback(cancel: &AtomicBool, percent: &dyn Fn(u32)) -> impl Fn(f32) -> bool {
    let told = std::cell::Cell::new(0u32);
    move |share| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let p = ((share * 100.0).floor() as u32).min(100);
        // A retry can start at zero after a partial encode. Keep checking
        // for cancellation while it catches up with the progress already shown.
        if p > told.get() {
            told.set(p);
            percent(p);
            // A cancellation during the last update gets no next frame to
            // stop the writer before it finishes and flushes the file.
            return !cancel.load(Ordering::Relaxed);
        }
        true
    }
}

fn ask_for_trim(mut ask: impl FnMut(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    let mut title = "Save trimmed video with a new name";
    loop {
        let path = ask(title)?;
        title = match path.try_exists() {
            Ok(false) => return Some(path),
            Ok(true) => "That name is taken. Choose a new name",
            Err(_) => "Can’t check that location. Choose another folder",
        };
    }
}

/// The trim job, as the window's worker runs it: frames `range` of `src` into a temporary
/// file beside it, then placed as "<name> (trimmed).mp4" ([`place_trimmed`]);
/// `percent` is told each time the whole percent done advances; `cancel` stops it. A
/// cancelled or failed job leaves no file, even one that finished as it was cancelled.
pub fn run_trim(
    src: &Path,
    range: TrimRange,
    cancel: &AtomicBool,
    percent: &dyn Fn(u32),
) -> Result<PathBuf, MediaError> {
    run_pending_trim(src, range, cancel, percent).map(PendingTrim::keep)
}

fn run_pending_trim(
    src: &Path,
    range: TrimRange,
    cancel: &AtomicBool,
    percent: &dyn Fn(u32),
) -> Result<PendingTrim, MediaError> {
    write_trim(src, range, cancel, percent, None)
}

pub(super) fn write_trim(
    src: &Path,
    range: TrimRange,
    cancel: &AtomicBool,
    percent: &dyn Fn(u32),
    destination: Option<&Path>,
) -> Result<PendingTrim, MediaError> {
    // A replacement trim waits for this worker to finish after Cancel.
    if cancel.load(Ordering::Relaxed) {
        return Err(MediaError::Cancelled);
    }
    let (temp, reservation) =
        snip_media::reserve_temporary(|| trim_temp_path(destination.unwrap_or(src)))
            .map_err(|e| MediaError::Disk(format!("cannot reserve a trimmed copy: {e}")))?;
    drop(reservation);
    trim_cancellable(src, range, &temp, cancel, trim_feedback(cancel, percent)).inspect_err(
        |_| {
            let _ = std::fs::remove_file(&temp);
        },
    )?;
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&temp);
        return Err(MediaError::Cancelled);
    }
    let placed = PendingTrim::new(temp.clone())
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&temp);
        })
        .and_then(|mut copy| {
            let Some(to) = destination else {
                return copy.place(src);
            };
            if let Err(error) = move_new(&copy.path, to) {
                copy.discard();
                return Err(error);
            }
            copy.path = to.to_path_buf();
            Ok(copy)
        })
        .map_err(|e| MediaError::Disk(format!("cannot place the trimmed copy: {e}")))?;
    if cancel.load(Ordering::Relaxed) {
        placed.discard();
        return Err(MediaError::Cancelled);
    }
    Ok(placed)
}

/// Moves the finished copy `temp` to the trimmed name of `original`
/// ([`trimmed_path_with`], `exists` telling which names are taken), never over a file:
/// should one appear under the name meanwhile (another window's trim), the next number
/// is taken. The name it got.
pub fn place_trimmed(
    temp: &Path,
    original: &Path,
    exists: impl Fn(&Path) -> bool,
) -> std::io::Result<PathBuf> {
    let dir = original.parent().unwrap_or(Path::new(""));
    let name = trimmed_name(&original.file_name().unwrap_or_default().to_string_lossy());
    place_copy(temp, dir, original, &name, exists)
}

/// Trim and GIF copies share the same no-replace move and retry on a race.
pub(super) fn place_copy(
    temp: &Path,
    dir: &Path,
    original: &Path,
    name: &str,
    exists: impl Fn(&Path) -> bool,
) -> std::io::Result<PathBuf> {
    let mut tried: Vec<PathBuf> = Vec::new();
    loop {
        let to = clip_copy_path(dir, original, name, |p| {
            exists(p) || tried.iter().any(|t| t == p)
        });
        match move_new(temp, &to) {
            Ok(()) => return Ok(to),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tried.len() < 1000 => {
                tried.push(to);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Reports trim result to the window. Until it accepts a saved copy,
/// dropping the message cancels the trim too.
pub(super) fn report_trim(
    r: Result<PendingTrim, MediaError>,
    cancel: &AtomicBool,
    id: u64,
    tx: &Sender<Done>,
) {
    let end = match r {
        Ok(copy) if cancel.load(Ordering::Relaxed) => {
            copy.discard();
            TrimEnd::Cancelled
        }
        Ok(copy) => match copy.pin() {
            Ok(ready) => TrimEnd::Saved(ready),
            Err(error) => {
                warn!(kind = ?error.kind(), "clip: trim changed before opening");
                TrimEnd::Failed
            }
        },
        Err(MediaError::Cancelled) => TrimEnd::Cancelled,
        Err(e) => {
            warn!(cause = e.category(), "clip: cannot trim");
            TrimEnd::Failed
        }
    };
    if let Err(e) = tx.send(Done::Trimmed(id, end))
        && let Done::Trimmed(_, TrimEnd::Saved(copy)) = e.0
    {
        info!("clip: the trim finished after its window closed; its copy goes");
        copy.discard();
    }
}

/// Whether `id` is a trim handle.
pub(super) fn is_handle(id: ControlId) -> bool {
    matches!(id, ControlId::TrimStart | ControlId::TrimEnd)
}

/// How a trim job ended.
pub(super) enum TrimEnd {
    /// The trimmed copy is there.
    Saved(ReadyTrim),
    /// Cancelled: no file.
    Cancelled,
    /// Failed: no file.
    Failed,
}

/// Trim mode.
#[derive(Debug, Clone, Copy)]
pub(super) struct TrimEdit {
    /// The frames kept.
    pub(super) range: TrimRange,
    /// A handle being dragged.
    pub(super) drag: Option<HandleDrag>,
}

/// A trim handle's drag.
#[derive(Debug, Clone, Copy)]
pub(super) struct HandleDrag {
    pub(super) id: ControlId,
    /// The pointer's distance from the kept part's edge where it took the handle.
    offset: i32,
    /// Several frames can share one pixel. Keep the exact one where the drag began.
    grab_x: i32,
    frame: u64,
    /// The clip played before (it plays on after).
    pub(super) played: bool,
}

impl HandleDrag {
    fn new(id: ControlId, x: i32, edge: i32, frame: u64, played: bool) -> Self {
        Self {
            id,
            offset: x - edge,
            grab_x: x,
            frame,
            played,
        }
    }

    pub(super) fn frame_at(self, timeline: &TimelineBar, x: i32, frames: u64) -> u64 {
        if x == self.grab_x {
            self.frame
        } else {
            timeline.frame_at(x - self.offset, frames)
        }
    }
}

/// A trim running on a worker.
pub(super) struct TrimJob {
    pub(super) id: u64,
    pub(super) cancel: Arc<AtomicBool>,
    /// From its Apply: its copy never replaces what was copied since.
    pub(super) ticket: ClipTicket,
}

/// Until the window accepts the result, the worker or its queued message
/// owns the copy. Hold the file from before the public rename so a later
/// copy cannot inherit its identity, even after a delete and recreate.
pub(super) struct PendingTrim {
    path: PathBuf,
    file: Option<std::fs::File>,
    #[cfg(test)]
    pub(super) cleaned: Option<Sender<()>>,
}

/// The lock is dropped first so cleanup can reopen the verified name
/// with DELETE access, even if an unread result dies in the queue.
pub(super) struct ReadyTrim {
    pin: Arc<std::fs::File>,
    copy: PendingTrim,
}

impl ReadyTrim {
    pub(super) fn keep(self) -> PathBuf {
        self.copy.keep()
    }

    fn discard(self) {
        drop(self.pin);
        self.copy.discard();
    }
}

impl PendingTrim {
    fn pin(self) -> std::io::Result<ReadyTrim> {
        let held = self.file.as_ref().ok_or(std::io::ErrorKind::NotFound)?;
        let pin = Arc::new(crate::clip_file::pin(held, &self.path)?);
        Ok(ReadyTrim { pin, copy: self })
    }

    pub(super) fn new(path: PathBuf) -> std::io::Result<Self> {
        let file = crate::clip_file::hold(&path)?;
        Ok(Self {
            path,
            file: Some(file),
            #[cfg(test)]
            cleaned: None,
        })
    }

    pub(super) fn place(mut self, src: &Path) -> std::io::Result<Self> {
        match place_trimmed(&self.path, src, Path::exists) {
            Ok(path) => {
                self.path = path;
                Ok(self)
            }
            Err(e) => {
                self.discard();
                Err(e)
            }
        }
    }

    pub(super) fn keep(mut self) -> PathBuf {
        self.file.take();
        std::mem::take(&mut self.path)
    }

    fn removal(&mut self) -> Option<RemoveOnDrop> {
        Some(RemoveOnDrop {
            file: self.file.take()?,
            path: std::mem::take(&mut self.path),
        })
    }

    /// The worker can remove a cancelled result before it returns.
    fn discard(mut self) {
        drop(self.removal());
    }
}

impl Drop for PendingTrim {
    fn drop(&mut self) {
        if let Some(copy) = self.removal() {
            // The window closed with an unread result, or the job no
            // longer matches. No disk wait on the window thread.
            let worker = TempWorker::new();
            #[cfg(test)]
            let worker = (worker, self.cleaned.take());
            drop_elsewhere("facet-clip-trim", (copy, worker));
        }
    }
}

/// A file removed when dropped, only while its name still belongs to it.
struct RemoveOnDrop {
    path: PathBuf,
    file: std::fs::File,
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Err(e) = crate::clip_file::remove_copy(&self.file, &self.path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            warn!(
                code = e.raw_os_error(),
                "clip: cannot remove cancelled trim"
            );
        }
    }
}

impl State {
    // ---------- Trim mode ----------

    /// Trim mode on (Ctrl+E, Trim): the timeline becomes the strip with its handles round
    /// the whole clip, Cancel and Apply take the bar's right side, playback loops inside the
    /// kept part.
    pub(super) fn trim_requested(&mut self, now: Instant, from_keys: bool) {
        if self.trim.is_some() || self.player.is_none() || self.preparing() {
            return;
        }
        if self.flyout_open() {
            self.close_flyout(now);
        }
        let range = TrimRange {
            first: 0,
            last: self.frames.saturating_sub(1),
        };
        self.trim = Some(TrimEdit { range, drag: None });
        self.leaving = None;
        self.trim_presence.set(true, now);
        if let Some(p) = self.player.as_mut() {
            p.set_loop_range(Some(range));
        }
        self.bar_state.trimming = true;
        self.set_busy(None, now);
        self.kept_changed();
        self.focus = entry_focus(from_keys);
        self.rest_on(None, now);
        self.relayout();
        self.sync_bar_swap(now);
        self.sync_timeline_motion(now);
        if self.thumbs.len() == STRIP_CELLS {
            // Made before: they fade in again.
            self.strip_since = Some(now);
        }
        self.request_strip();
    }

    /// A trim runs (not one a cancel is winding down).
    pub(super) fn trim_running(&self) -> bool {
        self.trim_job
            .as_ref()
            .is_some_and(|j| !j.cancel.load(Ordering::Relaxed))
    }

    /// The bar's "Keeps …" for the kept part.
    pub(super) fn kept_changed(&mut self) {
        if let Some(t) = self.trim {
            (self.bar_state.kept_ms, self.bar_state.kept_frames) = kept_of(t.range, self.fps());
            self.parts.push(self.time_area());
        }
    }

    /// Trim mode off (Esc, Cancel), a running trim stopped (it leaves no file).
    pub(super) fn trim_cancel(&mut self, now: Instant) {
        if let Some(j) = &self.trim_job {
            info!("clip: trim cancelled");
            j.cancel.store(true, Ordering::Relaxed);
        }
        self.apply_queued = None;
        if self.trim.is_none() {
            return;
        }
        self.end_drags(now);
        self.leave_trim(now);
        if self.focus.is_some() {
            self.focus = Some(ControlId::ClipTrim);
        }
        self.rest_on(None, now);
        self.relayout();
        self.sync_bar_swap(now);
        self.sync_timeline_motion(now);
    }

    /// Out of trim mode: the whole clip plays again; the strip goes (its last range shows
    /// as it goes).
    pub(super) fn leave_trim(&mut self, now: Instant) {
        self.leaving = self.trim.take().map(|t| t.range);
        self.trim_presence.set(false, now);
        self.handle_hover = None;
        if let Some(p) = self.player.as_mut() {
            p.set_loop_range(None);
        }
        self.bar_state.trimming = false;
        self.set_busy(None, now);
        self.stop_strip();
    }

    /// Apply (Enter) writes the kept part to a new file beside the original.
    /// The bar shows the worker's progress.
    pub(super) fn trim_apply(&mut self, now: Instant) {
        self.trim_apply_at(ClipTicket::now(), now);
    }

    /// [`Self::trim_apply`], asked for at `ticket`.
    fn trim_apply_at(&mut self, ticket: ClipTicket, now: Instant) {
        if self.trim.is_none()
            || self.player.is_none()
            || too_short_to_trim(self.frames, self.fps())
        {
            return;
        }
        // One trim at a time: one that a cancel is winding down goes first.
        let job = self
            .trim_job
            .as_ref()
            .map(|j| j.cancel.load(Ordering::Relaxed));
        if !apply_now(job, ticket, &mut self.apply_queued) {
            return;
        }
        // A handle held with the mouse lets go: what shows is what is written.
        self.end_drags(now);
        let Some(t) = self.trim else {
            return;
        };
        let (src, range) = (self.path.clone(), t.range);
        let guard = self.external.clone();
        let owner = self.hwnd.0 as isize;
        self.jobs += 1;
        let id = self.jobs;
        let cancel = Arc::new(AtomicBool::new(false));
        let (flag, tx, wake) = (Arc::clone(&cancel), self.tx.clone(), self.wake.clone());
        // Counted from here, so the helper does not end before it has.
        let worker = TempWorker::new();
        let spawned = std::thread::Builder::new()
            .name("facet-clip-trim".into())
            .spawn(move || {
                let t0 = Instant::now();
                let told = |percent| {
                    let _ = tx.send(Done::TrimProgress(id, percent));
                    wake();
                };
                let r = if guard.is_some() {
                    let suggestion = trimmed_path(&src);
                    let name = suggestion
                        .file_stem()
                        .and_then(|n| n.to_str())
                        .unwrap_or("Trimmed video");
                    let folder = src.parent().unwrap_or(Path::new(""));
                    match ask_for_trim(|title| {
                        if flag.load(Ordering::Relaxed) {
                            None
                        } else {
                            snip_output::save_trim_dialog(owner, name, folder, title)
                        }
                    }) {
                        Some(to) => write_trim(&src, range, &flag, &told, Some(&to)),
                        None => Err(MediaError::Cancelled),
                    }
                } else {
                    run_pending_trim(&src, range, &flag, &told)
                };
                drop(guard);
                info!(
                    ms = t0.elapsed().as_millis() as u64,
                    frames = range.last - range.first + 1,
                    ok = r.is_ok(),
                    "clip: trim ended"
                );
                report_trim(r, &flag, id, &tx);
                drop(worker);
                wake();
            });
        if let Err(e) = &spawned {
            warn!("clip: no thread for the trim: {e}");
        }
        if spawned.is_err() {
            self.show_toast(ToastKind::Problem, SAVE_FAILED);
            return;
        }
        self.trim_job = Some(TrimJob { id, cancel, ticket });
        self.set_busy(Some(trimming_text(0)), now);
        // The handles lock and Apply waits: the focus goes to Cancel.
        if self
            .focus
            .is_some_and(|f| is_handle(f) || f == ControlId::TrimApply)
        {
            self.focus = Some(ControlId::TrimCancel);
        }
        self.relayout_bar();
        self.sync_timeline_motion(now);
        self.parts.push(self.timeline_area());
    }

    pub(super) fn trim_percent(&mut self, id: u64, percent: u32, now: Instant) {
        let current = self
            .trim_job
            .as_ref()
            .is_some_and(|j| j.id == id && !j.cancel.load(Ordering::Relaxed));
        if !current || self.trim.is_none() {
            return;
        }
        let text = trimming_text(percent);
        if self.bar_state.busy.as_deref() != Some(text.as_str()) {
            self.set_busy(Some(text), now);
            self.relayout_bar();
        }
    }

    pub(super) fn trimmed(&mut self, id: u64, end: TrimEnd, now: Instant) {
        let Some(job) = self.trim_job.take_if(|j| j.id == id) else {
            return;
        };
        let cancelled = job.cancel.load(Ordering::Relaxed);
        match end {
            TrimEnd::Saved(_) if cancelled => {}
            // A temporary clip (auto-save off) was copied, never saved: its trimmed copy
            // takes its place on the clipboard.
            TrimEnd::Saved(copy) => {
                // Both consumers run asynchronously. Hold the verified name
                // until the last of them has opened or published it.
                self.opening_trim = Some(Arc::clone(&copy.pin));
                let path = copy.keep();
                self.open_trimmed(path.clone(), now);
                if self.bar_state.temporary {
                    self.copy_file(path, job.ticket);
                } else {
                    self.show_toast(ToastKind::Done, SAVED);
                }
            }
            TrimEnd::Cancelled if cancelled => {}
            TrimEnd::Failed | TrimEnd::Cancelled => {
                if self.trim.is_some() {
                    self.set_busy(None, now);
                    self.relayout_bar();
                    self.sync_timeline_motion(now);
                    self.parts.push(self.timeline_area());
                }
                if !cancelled && matches!(end, TrimEnd::Failed) {
                    self.failed_save = true;
                    self.show_toast(ToastKind::Problem, SAVE_FAILED);
                }
            }
        }
        if let Some(ticket) = self.apply_queued.take() {
            // An Apply waited for this cancelled trim to wind down.
            self.trim_apply_at(ticket, now);
        }
    }

    /// The trimmed copy opens in this window: its title and its clip, trim mode off. The
    /// frame shown stays until the copy's first.
    pub(super) fn open_trimmed(&mut self, path: PathBuf, now: Instant) {
        info!("clip: the trimmed copy opens");
        self.end_drags(now);
        self.leave_trim(now);
        self.thumbs.clear();
        if self.focus.is_some() {
            self.focus = Some(ControlId::ClipTrim);
        }
        if let Some(p) = self.player.take() {
            drop_elsewhere("facet-clip-close", p);
        }
        let shown = self.shown_image;
        self.images.retain(|(k, _)| Some(*k) == shown);
        self.path = path;
        self.failed_save = false;
        if self.external.is_some() {
            self.external = Some(Default::default());
        }
        let title = HSTRING::from(clip_title(&self.path));
        // SAFETY: our window, on its thread; the string lives through the call. The
        // WM_SETTEXT it sends finds the state borrowed and goes to the default handling.
        if let Err(e) = unsafe { SetWindowTextW(self.hwnd, &title) } {
            warn!("clip: cannot set the title: {e}");
        }
        self.frames = 0;
        self.position = 0;
        self.playing = false;
        self.play_glyph.snap(PLAY_ICON);
        self.rest_on(None, now);
        self.relayout();
        self.sync_bar_swap(now);
        self.sync_timeline_motion(now);
        self.load(None);
    }

    /// A handle taken with the pointer at `p`: playback pauses while it moves (and goes on
    /// after), the picture shows the handle's frame.
    pub(super) fn grab_handle(&mut self, id: ControlId, p: Point, now: Instant) {
        let (Some(t), Some((k0, k1))) = (self.trim, self.timeline.trim) else {
            return;
        };
        let (edge, at) = if id == ControlId::TrimStart {
            (k0, t.range.first)
        } else {
            (k1, t.range.last)
        };
        let played = self.player.as_ref().is_some_and(Player::is_playing);
        if played && let Some(pl) = self.player.as_mut() {
            pl.pause();
        }
        if let Some(e) = self.trim.as_mut() {
            e.drag = Some(HandleDrag::new(id, p.x, edge, at, played));
        }
        self.sync_timeline_motion(now);
        self.capture();
        self.parts.push(self.timeline_area());
        if at != self.position {
            self.seek(at);
        }
    }

    /// Handle `id` to frame `frame` (held as [`drag_trim`] says): the loop, the strip and
    /// "Keeps …" follow, the picture seeks to its frame (the latest seek wins).
    pub(super) fn move_handle(&mut self, id: ControlId, frame: u64) {
        let Some(t) = self.trim else {
            return;
        };
        let min = min_kept_frames(self.fps());
        let Some(r) = handle_target(t.range, self.trim_running(), id, frame, self.frames, min)
        else {
            return;
        };
        if r != t.range {
            if let Some(e) = self.trim.as_mut() {
                e.range = r;
            }
            if let Some(p) = self.player.as_mut() {
                p.set_loop_range(Some(r));
            }
            self.kept_changed();
            self.timeline = self.timeline_at(self.position);
            self.parts.push(self.timeline_area());
        }
        let at = if id == ControlId::TrimStart {
            r.first
        } else {
            r.last
        };
        if at != self.position {
            self.seek(at);
        }
    }

    /// Left or Right on a focused handle: it moves one frame.
    pub(super) fn nudge_handle(&mut self, id: ControlId, by: i64) {
        let Some(t) = self.trim.filter(|_| !self.trim_running()) else {
            return;
        };
        let at = if id == ControlId::TrimStart {
            t.range.first
        } else {
            t.range.last
        };
        self.move_handle(id, at.saturating_add_signed(by));
    }

    // ---------- The trim strip's frames ----------

    /// The strip's frames, decoded and downscaled off the UI thread on the kept isolated
    /// D3D11 device (`media_device`, `strip_thumbnails`), then uploaded once onto the UI
    /// renderer.
    pub(super) fn request_strip(&mut self) {
        if self.thumbs.len() == STRIP_CELLS || self.strip_job.is_some() {
            return;
        }
        self.thumbs.clear();
        let generation = self.renderer.generation();
        let path = self.path.clone();
        let wanted = strip_frames(self.frames.max(1));
        let height = self.px(STRIP_DIP).max(1) as u32;
        let job = Arc::new(StripJob::default());
        let worker = Arc::clone(&job);
        let closing = Arc::clone(&self.closing);
        let spawned = self.spawn("facet-clip-strip", move || {
            let t0 = Instant::now();
            let r = media_device()
                .and_then(|media| {
                    strip_thumbnails(&path, media.device(), &wanted, height, &|| {
                        worker.stop.load(Ordering::Acquire) || closing.load(Ordering::Acquire)
                    })
                })
                .map_err(|e| e.category());
            info!(
                ms = t0.elapsed().as_millis() as u64,
                ok = r.is_ok(),
                "clip: trim strip decoded"
            );
            Done::StripLoaded(r, generation, path)
        });
        if spawned {
            self.strip_job = Some(job);
        }
    }

    pub(super) fn strip_loaded(
        &mut self,
        r: Result<Vec<Bitmap>, &'static str>,
        generation: u64,
        path: &Path,
    ) {
        let job = self.strip_job.take();
        let stopped = job.is_some_and(|j| j.stop.load(Ordering::Acquire));
        let wanted = self.trim.is_some() && !self.closed;
        let ours = wanted && path == self.path;
        match r {
            Ok(bitmaps) if ours && generation == self.renderer.generation() => {
                self.thumbs.clear();
                for bmp in &bitmaps {
                    match self.renderer.image(bmp) {
                        Ok(img) => self.thumbs.push(img),
                        Err(e) => {
                            warn!("clip: cannot upload trim strip frame: {e}");
                            self.thumbs.clear();
                            return;
                        }
                    }
                }
                if self.thumbs.len() == STRIP_CELLS {
                    self.strip_since = Some(Instant::now());
                    self.parts.push(self.timeline_area());
                }
            }
            // Decoded for the device before a reset, or stopped while trim mode came back
            // (left and entered again, a reset): that request waited for this answer. Not
            // after a decode that failed by itself, which would fail again.
            r if wanted && (stopped || r.is_ok()) => self.request_strip(),
            Ok(_) => {}
            Err(kind) if ours => warn!(kind, "clip: no frames for the trim strip"),
            Err(_) => {}
        }
    }

    /// How far the strip's frames have faded in at `now` (167 ms).
    pub(super) fn strip_fade(&self, now: Instant) -> f32 {
        match self.strip_since {
            Some(t) if self.animate => (now.saturating_duration_since(t).as_secs_f32()
                / STRIP_FADE.as_secs_f32())
            .clamp(0.0, 1.0),
            _ => 1.0,
        }
    }

    /// The strip's frames are fading in.
    pub(super) fn strip_fading(&self, now: Instant) -> bool {
        self.trim.is_some()
            && self.animate
            && self
                .strip_since
                .is_some_and(|t| now.saturating_duration_since(t) < STRIP_FADE)
    }

    /// Cancels any in-flight trim-strip decode; partial frames are cleared (all or none show).
    pub(super) fn stop_strip(&mut self) {
        if let Some(j) = &self.strip_job {
            j.stop.store(true, Ordering::Release);
        }
        if self.thumbs.len() < STRIP_CELLS {
            self.thumbs.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn a_cancelled_trim_never_tries_to_reserve_a_file() {
        let dir = TestDir::new("trim-cancel");
        let src = dir.join("missing").join("clip.mp4");
        let range = TrimRange { first: 5, last: 90 };
        let result = run_trim(&src, range, &AtomicBool::new(true), &|_| {
            panic!("started a cancelled job")
        });
        assert!(matches!(result, Err(MediaError::Cancelled)));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn cancellation_during_the_last_trim_update_stops_the_writer() {
        let cancel = AtomicBool::new(false);
        let tell = |percent| {
            assert_eq!(percent, 100);
            cancel.store(true, Ordering::Relaxed);
        };
        let feedback = trim_feedback(&cancel, &tell);
        assert!(!feedback(1.0));
    }

    #[test]
    fn trim_feedback_stays_in_order_when_the_encoder_starts_again() {
        let cancel = AtomicBool::new(false);
        let seen = std::cell::RefCell::new(Vec::new());
        let tell = |p| seen.borrow_mut().push(p);
        let feedback = trim_feedback(&cancel, &tell);
        for share in [0., 0.125, 0.25, 0., 0.125, 0.25, 0.5, 1.] {
            assert!(feedback(share));
        }
        assert_eq!(*seen.borrow(), [12, 25, 50, 100]);
        cancel.store(true, Ordering::Relaxed);
        assert!(!feedback(0.25));
    }

    #[test]
    fn a_trim_drag_uses_the_release_point_even_without_a_last_move() {
        let renderer = Renderer::new(snip_render::Backend::Software).unwrap();
        let window =
            ClipWindow::make(Rc::new(renderer), "clip.mp4".into(), Arc::new(|| {})).unwrap();
        let mut s = window.state.borrow_mut();
        s.frames = 600;
        s.layout_k = 1.0;
        s.relayout();
        let track = s.layout.timeline;
        let d = HandleDrag::new(ControlId::TrimEnd, track.right + 5, track.right, 599, false);
        s.trim = Some(TrimEdit {
            range: TrimRange {
                first: 0,
                last: 599,
            },
            drag: Some(d),
        });
        let x = (track.left + track.right) / 2;
        let end = s.timeline.frame_at(x, s.frames);
        s.left_up(
            Point {
                x: x + 5,
                y: track.top,
            },
            Instant::now(),
        );
        assert_eq!(s.trim.unwrap().range.last, end);
        assert_eq!(s.position, end);
        assert!(!s.dragging_handle());
    }

    #[test]
    fn a_trim_handle_keeps_the_exact_frame_at_the_grab_position() {
        let track = Rect {
            left: 30,
            right: 570,
            top: 0,
            bottom: 60,
        };
        for frames in [30, 600, 3600, 36000] {
            let range = (137.min(frames / 4), frames - 1 - 137.min(frames / 4));
            let t = timeline_bar(track, frames, 0, Some(range));
            let (left, right) = t.trim.unwrap();
            for (id, edge, at, offset) in [
                (ControlId::TrimStart, left, range.0, -7),
                (ControlId::TrimEnd, right, range.1, 7),
            ] {
                let grab = edge + offset;
                let d = HandleDrag::new(id, grab, edge, at, false);
                assert_eq!(d.frame_at(&t, grab, frames), at, "{id:?}, {frames} frames");
                assert_eq!(d.frame_at(&t, track.left + offset, frames), 0);
                assert_eq!(d.frame_at(&t, track.right + offset, frames), frames - 1);
                assert_eq!(d.frame_at(&t, grab, frames), at);
            }
        }
    }

    #[test]
    fn windows_review_trim_asks_for_an_unused_name_before_encoding() {
        let dir = TestDir::new("trim-choice");
        let taken = dir.join("old.mp4");
        let fresh = dir.join("new.mp4");
        std::fs::write(&taken, b"keep").unwrap();
        for (bad, reason) in [
            (taken.clone(), "taken"),
            (PathBuf::from("bad\0name"), "location"),
        ] {
            let mut choices = [bad, fresh.clone()].into_iter();
            let picked = ask_for_trim(|title| {
                if choices.len() == 1 {
                    assert!(title.contains(reason));
                }
                choices.next()
            });
            assert_eq!(picked.as_ref(), Some(&fresh));
        }
        let mut cancel = [taken].into_iter();
        assert_eq!(ask_for_trim(|_| cancel.next()), None);
    }

    /// Placing a trimmed copy in a deep folder whose destination crosses Windows' 260-char
    /// `MAX_PATH` succeeds without `MoveFileExW` failing on the non-prefixed path.
    #[test]
    fn place_trimmed_succeeds_past_max_path() {
        let base = TestDir::new("trim-long");
        let mut deep = base.to_path_buf();
        while deep.as_os_str().len() < 235 {
            deep = deep.join("segment_0123456789abcdef");
        }
        std::fs::create_dir_all(&deep).unwrap();
        let original = deep.join("Screen Recording 2026-12-25 123456.mp4");
        let temp = deep.join(format!("~facet.{}-0.facet-trim", std::process::id()));
        std::fs::write(&temp, b"trimmed").unwrap();
        let placed = place_trimmed(&temp, &original, Path::exists);
        let ok = placed
            .as_ref()
            .is_ok_and(|p| p.exists() && std::fs::read(p).ok().as_deref() == Some(b"trimmed"));
        assert!(ok, "place_trimmed failed past MAX_PATH: {placed:?}");
    }

    #[test]
    fn trim_and_its_number_fit_a_full_length_clip_name() -> std::io::Result<()> {
        let dir = TestDir::new("trim-name");
        let original = dir.join(format!("a{}.mp4", "\u{1f3a5}".repeat(125)));
        std::fs::write(&original, b"source")?;
        let temp = dir.join("part");
        std::fs::write(&temp, b"first")?;
        let first = place_trimmed(&temp, &original, Path::exists)?;
        assert!(first.to_string_lossy().ends_with(" (trimmed).mp4"));
        std::fs::write(&temp, b"second")?;
        // A second worker may have placed the first file after our check.
        let second = place_trimmed(&temp, &original, |_| false)?;
        assert!(second.to_string_lossy().ends_with(" (trimmed) (2).mp4"));
        for path in [&first, &second] {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with("a\u{1f3a5}") && name.encode_utf16().count() <= 255);
        }
        assert_eq!(std::fs::read(original)?, b"source");
        assert_eq!(std::fs::read(first)?, b"first");
        assert_eq!(std::fs::read(second)?, b"second");
        Ok(())
    }

    #[test]
    fn trim_temp_path_stays_short_near_max_path_and_matches_temp_owner() {
        let pid = std::process::id();
        let deep_dir = format!(
            r"D:\{}\{}\{}",
            "a".repeat(65),
            "b".repeat(65),
            "c".repeat(65)
        );
        let clip = Path::new(&deep_dir).join("Screen Recording 2026-12-25 123456.mp4");
        let temp = trim_temp_path(&clip);
        assert!(temp.as_os_str().len() < 260, "{}", temp.display());
        let name = temp.file_name().unwrap().to_string_lossy();
        assert_eq!(super::super::temp_work::temp_owner(&name), Some(pid));
    }
}
