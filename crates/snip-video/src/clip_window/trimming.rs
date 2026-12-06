//! Trim mode of the clip window the pure parts (keys, handles,
//! readouts, the strip's frames, the layout's motion, the trimmed copy's name and its
//! placing, the trim job), and the window's trim mode and trim strip.

use super::*;

use std::sync::atomic::AtomicU32;

use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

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
    let name = original
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    unique_path(dir, &trimmed_name(&name), exists)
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
/// About a frame: a fade is looked at once more after its end.
const FRAME_SLACK: Duration = Duration::from_millis(20);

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

/// What Apply does given the trim job there is (`Some(cancelled)`) or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Apply {
    /// A trim starts.
    Start,
    /// A cancelled trim still winds down: this one starts once it has.
    Queue,
    /// A trim runs: nothing.
    Ignore,
}

/// See [`Apply`].
pub fn apply_now(job: Option<bool>) -> Apply {
    match job {
        None => Apply::Start,
        Some(true) => Apply::Queue,
        Some(false) => Apply::Ignore,
    }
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

/// The trim job, as the window's worker runs it: frames `range` of `src` into a temporary
/// file beside it, then placed as "<name> (trimmed).mp4" ([`place_trimmed`]);
/// `percent` is told each time the whole percent done changes; `cancel` stops it. A
/// cancelled or failed job leaves no file, even one that finished as it was cancelled.
pub fn run_trim(
    src: &Path,
    range: TrimRange,
    cancel: &AtomicBool,
    percent: &dyn Fn(u32),
) -> Result<PathBuf, MediaError> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = src
        .file_name()
        .map(|f| trimmed_name(&f.to_string_lossy()))
        .unwrap_or_default();
    let temp = src.with_file_name(format!("~{name}.{}-{n}.facet-trim", std::process::id()));
    let told = std::cell::Cell::new(0u32);
    trim(src, range, &temp, |share| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let p = ((share * 100.0).floor() as u32).min(100);
        if p != told.get() {
            told.set(p);
            percent(p);
        }
        true
    })?;
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&temp);
        return Err(MediaError::Cancelled);
    }
    let placed = place_trimmed(&temp, src, Path::exists).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        MediaError::Disk(format!("cannot place the trimmed copy: {e}"))
    })?;
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&placed);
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
    let mut tried: Vec<PathBuf> = Vec::new();
    loop {
        let to = trimmed_path_with(original, |p| exists(p) || tried.contains(&p.to_path_buf()));
        match move_new(temp, &to) {
            Ok(()) => return Ok(to),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tried.len() < 1000 => {
                tried.push(to);
            }
            Err(e) => return Err(e),
        }
    }
}

/// Renames `from` to `to` in the same folder, failing (`AlreadyExists`) rather than
/// replacing a file at `to`.
fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from_w, to_w) = (
        HSTRING::from(from.as_os_str()),
        HSTRING::from(to.as_os_str()),
    );
    // SAFETY: both strings are NUL-terminated and live through the call. Without
    // MOVEFILE_REPLACE_EXISTING the move fails when `to` exists.
    unsafe { MoveFileExW(&from_w, &to_w, MOVEFILE_WRITE_THROUGH) }
        .map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xffff))
}

/// Reports trim result `r` with `send` (false: no window is left to take it). A copy that
/// finished as it was cancelled (`cancel`), or that no window takes, is removed: a closed
/// window cancelled its trim.
pub(super) fn report_trim(
    r: Result<PathBuf, MediaError>,
    cancel: &AtomicBool,
    send: impl FnOnce(TrimEnd) -> bool,
) {
    let end = match r {
        Ok(p) if cancel.load(Ordering::Relaxed) => {
            let _ = std::fs::remove_file(&p);
            TrimEnd::Cancelled
        }
        Ok(p) => TrimEnd::Saved(p),
        Err(MediaError::Cancelled) => TrimEnd::Cancelled,
        Err(e) => {
            warn!("clip: cannot trim: {e}");
            TrimEnd::Failed
        }
    };
    let saved = match &end {
        TrimEnd::Saved(p) => Some(p.clone()),
        _ => None,
    };
    if !send(end)
        && let Some(p) = saved
    {
        info!("clip: the trim finished after its window closed; its copy goes");
        let _ = std::fs::remove_file(p);
    }
}

/// Whether `id` is a trim handle.
pub(super) fn is_handle(id: ControlId) -> bool {
    matches!(id, ControlId::TrimStart | ControlId::TrimEnd)
}

/// How a trim job ended.
pub(super) enum TrimEnd {
    /// The trimmed copy is there.
    Saved(PathBuf),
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
    pub(super) offset: i32,
    /// The clip played before (it plays on after).
    pub(super) played: bool,
}

/// A trim running on a worker.
pub(super) struct TrimJob {
    pub(super) id: u64,
    pub(super) cancel: Arc<AtomicBool>,
}

/// The trim strip's frames being made: a player of their own, each frame sought in turn.
pub(super) struct StripLoad {
    pub(super) player: Player,
    pub(super) wanted: [u64; STRIP_CELLS],
}

/// A file removed when dropped: a trimmed copy that finished as it was cancelled, removed
/// off the window's thread by [`drop_elsewhere`].
pub(super) struct RemoveOnDrop(pub(super) PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.0) {
            warn!("clip: cannot remove {}: {e}", self.0.display());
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
        self.apply_queued = false;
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

    /// Apply (Enter): the kept part re-encoded on a worker into a new file beside the
    /// original ([`TRIM_REPLACES_ORIGINAL`] is false); the bar counts the percent meanwhile.
    pub(super) fn trim_apply(&mut self, now: Instant) {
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
        match apply_now(job) {
            Apply::Start => {}
            Apply::Queue => {
                self.apply_queued = true;
                return;
            }
            Apply::Ignore => return,
        }
        // A handle held with the mouse lets go: what shows is what is written.
        self.end_drags(now);
        let Some(t) = self.trim else {
            return;
        };
        let (src, range) = (self.path.clone(), t.range);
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
                let r = run_trim(&src, range, &flag, &told);
                info!(
                    ms = t0.elapsed().as_millis() as u64,
                    frames = range.last - range.first + 1,
                    ok = r.is_ok(),
                    "clip: trim ended"
                );
                report_trim(r, &flag, |end| tx.send(Done::Trimmed(id, end)).is_ok());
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
        self.trim_job = Some(TrimJob { id, cancel });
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
            TrimEnd::Saved(path) if cancelled => {
                // It finished as it was cancelled: no file, as cancelled.
                drop_elsewhere("facet-clip-trim", RemoveOnDrop(path));
            }
            // A temporary clip (auto-save off) was copied, never saved: its trimmed copy
            // takes its place on the clipboard.
            TrimEnd::Saved(path) if self.bar_state.temporary => {
                self.open_trimmed(path.clone(), now);
                self.copy_file(path);
            }
            TrimEnd::Saved(path) => {
                self.open_trimmed(path, now);
                self.show_toast(ToastKind::Done, SAVED);
            }
            TrimEnd::Cancelled => {}
            TrimEnd::Failed => {
                if self.trim.is_some() {
                    self.set_busy(None, now);
                    self.relayout_bar();
                    self.sync_timeline_motion(now);
                    self.parts.push(self.timeline_area());
                }
                if !cancelled {
                    self.show_toast(ToastKind::Problem, SAVE_FAILED);
                }
            }
        }
        if std::mem::take(&mut self.apply_queued) && self.trim.is_some() {
            // An Apply waited for this cancelled trim to wind down.
            self.trim_apply(now);
        }
    }

    /// The trimmed copy opens in this window: its title and its clip, trim mode off. The
    /// frame shown stays until the copy's first.
    pub(super) fn open_trimmed(&mut self, path: PathBuf, now: Instant) {
        info!(path = %path.display(), "clip: the trimmed copy opens");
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
            e.drag = Some(HandleDrag {
                id,
                offset: p.x - edge,
                played,
            });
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

    /// The strip's frames, made once per clip: a player of their own opened on a worker.
    pub(super) fn request_strip(&mut self) {
        if self.thumbs.len() == STRIP_CELLS || self.strip.is_some() || self.strip_opening {
            return;
        }
        self.thumbs.clear();
        let generation = self.renderer.generation();
        let (path, device) = (self.path.clone(), self.renderer.device());
        self.strip_opening = self.spawn("facet-clip-strip", move || {
            let r = GraphicsDevice::on(&device)
                .and_then(|g| Player::open(&path, &g))
                .map_err(|e| e.to_string());
            Done::StripOpened(r, generation, path)
        });
    }

    pub(super) fn strip_opened(&mut self, r: Result<Player, String>, generation: u64, path: &Path) {
        self.strip_opening = false;
        let ours = self.trim.is_some() && path == self.path;
        match r {
            Ok(mut p) if ours && generation == self.renderer.generation() => {
                p.set_muted(true);
                let wanted = strip_frames(p.frames());
                p.seek_frame(wanted[0]);
                self.thumbs.clear();
                self.strip = Some(StripLoad { player: p, wanted });
            }
            Ok(p) => {
                drop_elsewhere("facet-clip-strip", p);
                if ours {
                    // Opened on a device lost since: again on the new one.
                    self.request_strip();
                }
            }
            Err(e) => warn!("clip: no frames for the trim strip: {e}"),
        }
    }

    /// The strip's next frame, if its player has it: made into a small picture, the next
    /// one sought; once all are there, the strip shows them.
    pub(super) fn strip_step(&mut self) {
        let texture = {
            let Some(s) = self.strip.as_mut() else {
                return;
            };
            if let Some(e) = s.player.error() {
                warn!("clip: the trim strip's frames stopped: {e}");
                self.stop_strip();
                return;
            }
            let Some(t) = s.player.frame() else {
                return;
            };
            t.clone()
        };
        match self.thumbnail(&texture) {
            Ok(t) => self.thumbs.push(t),
            Err(e) => {
                warn!("clip: cannot make the trim strip's frames: {e}");
                self.stop_strip();
                return;
            }
        }
        let next = self.thumbs.len();
        if let Some(s) = self.strip.as_mut()
            && let Some(&f) = s.wanted.get(next)
        {
            s.player.seek_frame(f);
            return;
        }
        if let Some(s) = self.strip.take() {
            drop_elsewhere("facet-clip-strip", s.player);
        }
        self.strip_since = Some(Instant::now());
        self.parts.push(self.timeline_area());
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
                // One frame past the end, so the last frame paints it whole.
                .is_some_and(|t| now.saturating_duration_since(t) < STRIP_FADE + FRAME_SLACK)
    }

    /// The strip's frames stop being made; those made so far go (all or none show).
    pub(super) fn stop_strip(&mut self) {
        if let Some(s) = self.strip.take() {
            drop_elsewhere("facet-clip-strip", s.player);
        }
        if self.thumbs.len() < STRIP_CELLS {
            self.thumbs.clear();
        }
    }

    /// `texture` (a frame of the strip's player) as a picture the strip's height, the
    /// video's aspect: an off-screen target of its own, painted once.
    pub(super) fn thumbnail(&self, texture: &ID3D11Texture2D) -> Result<(Target, Image), WinError> {
        let frame = self.renderer.texture_image(texture)?;
        let s = frame.size();
        let h = self.px(STRIP_DIP).max(1) as u32;
        let w = (u64::from(h) * u64::from(s.w) / u64::from(s.h.max(1))).clamp(1, 4096) as u32;
        let mut target = self.renderer.offscreen(Size { w, h })?;
        let mut p = target.begin()?;
        p.bitmap(
            &frame,
            Rect {
                left: 0,
                top: 0,
                right: s.w as i32,
                bottom: s.h as i32,
            },
            RectF {
                left: 0.0,
                top: 0.0,
                right: w as f32,
                bottom: h as f32,
            },
        );
        p.finish()?;
        let image = target.as_image();
        Ok((target, image))
    }
}
