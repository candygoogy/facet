//! Loading and checking a clip, and the window's public face.

use super::*;

/// The player for the clip at `path`, decoding on the kept media device ([`media_device`]:
/// the one the recording just ended on, so a Stop makes none) and shown on `device`: a
/// fragmented clip is remuxed first
/// (`remuxing` is called as it starts), so it seeks exactly; should the remux fail, the clip
/// plays as it is. The remux stops, leaving the clip as it was and no temporary, once
/// `cancelled` says so (the window closed, or the helper ends). The caller holds a
/// [`TempWorker`] meanwhile, so the helper waits for it.
pub fn load_clip(
    path: &Path,
    device: &ID3D11Device,
    remuxing: &dyn Fn(),
    cancelled: &dyn Fn() -> bool,
) -> Result<Player, MediaError> {
    if clip_is_fragmented(path)? {
        remuxing();
        let t0 = Instant::now();
        let remuxed = remux_unless(path, REMUX_LIMIT, &|| cancelled() || temp_work_cut());
        if matches!(remuxed, Err(MediaError::Cancelled)) {
            return Err(MediaError::Cancelled);
        }
        match remuxed {
            Ok(()) => info!(
                ms = t0.elapsed().as_millis() as u64,
                "clip: a fragmented clip remuxed before playing"
            ),
            Err(e) => warn!(
                kind = e.category(),
                "clip: the remux failed, playing original"
            ),
        }
    }
    play_file(path, device)
}

/// Runs `load` with the clip `held` at its name, up to the remux at most: that puts a new
/// file in its place.
pub(super) fn load_held<R>(
    held: Option<std::fs::File>,
    remuxing: &dyn Fn(),
    load: impl FnOnce(&dyn Fn()) -> R,
) -> R {
    let held = std::cell::Cell::new(held);
    load(&|| {
        drop(held.take());
        remuxing();
    })
}

pub(super) type ExternalSource = std::sync::OnceLock<snip_win::transfer_file::ExternalClip>;

// Bound slow disk and network reads even when their windows close first.
static VALIDATING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(super) const MAX_VALIDATING: usize = 4;
pub(super) struct Validation;
impl Validation {
    pub(super) fn begin() -> Result<Self, &'static str> {
        VALIDATING
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_VALIDATING).then_some(n + 1)
            })
            .map(|_| Self)
            .map_err(|_| "Other videos are opening. Try again in a moment")
    }
}
impl Drop for Validation {
    fn drop(&mut self) {
        VALIDATING.fetch_sub(1, Ordering::Release);
    }
}

pub(super) fn load_external<T, E>(
    guard: &ExternalSource,
    path: &Path,
    cancelled: &dyn Fn() -> bool,
    play: impl FnOnce() -> Result<T, E>,
) -> Result<T, &'static str> {
    let opened = if guard.get().is_none() {
        let _slot = Validation::begin()?;
        Some(snip_win::transfer_file::ExternalClip::open_unless(
            path, cancelled,
        )?)
    } else {
        None
    };
    if cancelled() {
        return Err("Opening cancelled");
    }
    let player = play().map_err(|_| {
        opened
            .as_ref()
            .or_else(|| guard.get())
            .map_or(OPEN_FAILED, |lock| lock.playback_error())
    })?;
    if let Some(lock) = opened {
        let _ = guard.set(lock);
    }
    Ok(player)
}

// The external path must never enter the remux branch, even on a device reset.
pub(super) fn play_file(path: &Path, device: &ID3D11Device) -> Result<Player, MediaError> {
    let t0 = Instant::now();
    let media = media_device()
        .inspect_err(|e| warn!("clip: no media device ({e}); the player decodes on the window's"))
        .ok();
    let device_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let player = Player::open_isolated(path, media.as_ref().map(|m| m.device()), device);
    info!(
        device_ms,
        open_ms = t0.elapsed().as_secs_f64() * 1000.0 - device_ms,
        "clip: player open phases"
    );
    player
}

/// Where a player taken down by a graphics reset was.
#[derive(Debug, Clone, Copy)]
pub(super) struct Resume {
    pub(super) frame: u64,
    pub(super) playing: bool,
}

/// The window's frames from its showing to [`OPEN_TRACE`] later, for the log: it asks for
/// every display frame meanwhile, so a gap tells the window's thread was held up during the
/// open's motion (Windows' own and the first frame's fade).
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct OpenTrace {
    since: Option<Instant>,
    last: Option<Instant>,
    frames: u32,
    longest_gap: Duration,
}

impl OpenTrace {
    pub(super) fn start(&mut self, now: Instant) {
        *self = OpenTrace {
            since: Some(now),
            last: Some(now),
            ..OpenTrace::default()
        };
    }

    pub(super) fn due(&self) -> Option<Instant> {
        self.since.map(|s| s + OPEN_TRACE)
    }

    /// A frame at `now`; the summary once the traced time is over.
    pub(super) fn frame(&mut self, now: Instant) -> Option<(u32, Duration)> {
        let since = self.since?;
        if let Some(l) = self.last {
            self.longest_gap = self.longest_gap.max(now.saturating_duration_since(l));
        }
        self.last = Some(now);
        self.frames += 1;
        if now.saturating_duration_since(since) < OPEN_TRACE {
            return None;
        }
        self.since = None;
        Some((self.frames, self.longest_gap))
    }
}

/// Whether a player just opened starts playing: where it was after a graphics reset, else
/// only if Play was pressed while it opened (`queued`).
pub(super) fn opens_playing(resume: Option<Resume>, queued: bool) -> bool {
    resume.map_or(queued, |r| r.playing)
}

/// Whether the stand-in (the recording's first frame, shown before the clip can play) is
/// drawn under the player's frame: until that frame is there and while it fades in at
/// opacity `first`. The player's first frame is the same picture, so the swap is unseen.
pub(super) fn stand_in_shows(player_frame: bool, first: f32) -> bool {
    !player_frame || first < 1.0
}

impl ClipWindow {
    /// Opens a window for the clip at `path` (checked by the caller), painting with
    /// `renderer` (made on a video-capable device), its player opened on a worker; `wake`
    /// wakes the loop when a worker reports. The window shows with its first frame.
    pub fn open(renderer: Rc<Renderer>, path: PathBuf, wake: Wake) -> Result<ClipWindow, WinError> {
        Self::open_held(renderer, path, wake, None)
    }

    /// [`ClipWindow::open`] for a clip `held` at its name until its player has opened it.
    pub(crate) fn open_held(
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
        held: Option<std::fs::File>,
    ) -> Result<ClipWindow, WinError> {
        let window = ClipWindow::make(renderer, path, wake)?;
        {
            let mut s = window.state.borrow_mut();
            s.opening_held = held;
            s.load(None);
        }
        Ok(window)
    }

    /// Only for an explicit Explorer request. Keep the source locked for
    /// reading until the last worker and the window have let it go.
    pub(crate) fn open_external(
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
    ) -> Result<Self, WinError> {
        let window = Self::make_for(renderer, path, wake, true)?;
        window.state.borrow_mut().load(None);
        Ok(window)
    }

    /// Keep a normal recording window distinct from an Explorer view.
    pub(crate) fn external(&self) -> bool {
        self.state.borrow().external.is_some()
    }

    /// The window for a recording the user just stopped, to review once its file is closed
    /// ([`ClipWindow::finished`]): made hidden, the clip not opened yet, and brought to the
    /// foreground now. The Stop lets this process take the foreground (the click on the
    /// record bar went to it; Core hands its right on with Win+Shift+R), but only until the
    /// user's next input elsewhere, which comes long before the file is closed; a process
    /// whose window is in front keeps the right, so the window shows in front then.
    ///
    /// With `stand_in` (the recording's first frame on the renderer's device, and the time
    /// recorded in milliseconds) it shows at the loop's next frame (the record bar's leave has
    /// begun on screen by then), sized to the clip, on that frame: the clip
    /// opens paused on it, so the player's own first frame takes over unseen, fading in over
    /// it. Its controls wait until the clip can play.
    pub(crate) fn open_ahead(
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
        stand_in: Option<(ID3D11Texture2D, u64)>,
    ) -> Result<ClipWindow, WinError> {
        let window = ClipWindow::make(renderer, path, wake)?;
        {
            let mut s = window.state.borrow_mut();
            s.ahead = true;
            s.stopped_at = Some(s.opened);
        }
        let t = snip_win::try_foreground(window.hwnd());
        info!(
            taken = t.ours,
            set = t.set,
            attach_tried = t.attach_tried,
            attached = t.attached,
            "clip: made at the Stop, hidden; the foreground"
        );
        window.state.borrow_mut().stand_in_due = stand_in;
        Ok(window)
    }

    /// The clip's file is closed: the clip opens, and the window made by
    /// [`ClipWindow::open_ahead`] shows with its first frame, as one [`ClipWindow::open`]
    /// made now.
    pub fn finished(&self) {
        let mut s = self.state.borrow_mut();
        s.ahead = false;
        s.opened = Instant::now();
        s.load(None);
    }

    /// Closes it as the user's close does (Windows' close motion); drop it afterwards.
    pub fn close(&self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.close();
        }
    }

    /// Whether it has shown (a window made at the Stop may show before the clip is there).
    pub fn shown(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.shown)
    }

    /// The window and its state, hidden, the clip not opened yet.
    pub(super) fn make(
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
    ) -> Result<ClipWindow, WinError> {
        Self::make_for(renderer, path, wake, false)
    }

    fn make_for(
        renderer: Rc<Renderer>,
        path: PathBuf,
        wake: Wake,
        external: bool,
    ) -> Result<Self, WinError> {
        let opened = Instant::now();
        renderer.recover_if_lost()?;
        register_frame_class(CLASS, Some(window_proc))?;
        let (work, scale) = cursor_work_area()?;
        let client_size = Size {
            w: (work.width() as f32 * 0.6) as u32,
            h: (work.height() as f32 * 0.6) as u32,
        };
        let client = centred_client(client_size, work, scale);
        let outer = frame_outer_for(client, scale * 96 / 100);
        let title = HSTRING::from(clip_title(&path));
        // SAFETY: the class is registered; the strings live through the call. The window is
        // destroyed by `ClipWindow`'s drop.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW,
                CLASS,
                &title,
                WS_OVERLAPPEDWINDOW,
                outer.left,
                outer.top,
                outer.right - outer.left,
                outer.bottom - outer.top,
                None,
                None,
                None,
                None,
            )
        }
        .map_err(|e| WinError::new("clip: CreateWindowExW", e.code().0))?;
        match State::new(hwnd, renderer, path, wake, opened, external) {
            Ok(state) => {
                let window = ClipWindow {
                    state: Box::new(RefCell::new(state)),
                };
                let ptr: *const RefCell<State> = &*window.state;
                // SAFETY: our window; the pointer stays valid until `drop` clears it, before
                // the box is freed.
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize) };
                Ok(window)
            }
            Err(e) => {
                // SAFETY: our window, made above, with no state pointer.
                let _ = unsafe { DestroyWindow(hwnd) };
                Err(e)
            }
        }
    }

    /// The clip shown.
    pub fn path(&self) -> PathBuf {
        self.state.borrow().path.clone()
    }

    /// The window.
    pub fn hwnd(&self) -> isize {
        self.state.borrow().hwnd.0 as isize
    }

    /// Whether the user closed it (drop it then).
    pub fn closed(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.closed)
    }

    /// Tell the helper when the last decoder has let go of this closed clip.
    pub(crate) fn after_decoders(&self, ready: Wake) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.give_back = Some(ready);
        }
    }

    /// Shows it in front (another `OpenClip` for the same file).
    pub(crate) fn bring_to_front(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut()
            && state.external.is_some()
            && !state.loading
            && state.player.is_none()
            && !state.closed
        {
            state.load(None);
        }
        let hwnd = self.hwnd();
        if self.state.try_borrow().is_ok_and(|s| s.shown) {
            let _ = snip_win::bring_to_front(hwnd);
        }
    }

    /// Whether it needs the display's next frame at `now`: playing, a frame on its way,
    /// something moving, or something to repaint.
    pub fn needs_frame(&self, now: Instant) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.needs_frame(now))
    }

    /// When it next needs to be looked at while still (a toast's leave, a tooltip, its
    /// showing).
    pub(crate) fn next_due(&self, now: Instant) -> Option<Instant> {
        self.state.try_borrow().ok().and_then(|s| s.next_due(now))
    }

    /// Handles what the workers reported.
    pub fn turn(&self, now: Instant) {
        let (mut job, owner) = {
            let Ok(mut s) = self.state.try_borrow_mut() else {
                return;
            };
            s.turn(now);
            let Some(job) = s.sharing.take() else { return };
            if !s.share_ready() {
                return;
            }
            s.polling_share = true;
            (job, s.hwnd.0 as isize)
        };
        // ShowShareUIForWindow can pump messages. Release the window borrow first.
        let result = job.poll(owner);
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.polling_share = false;
            if s.sharing.is_some() || !s.share_ready() {
                return;
            }
            if result.is_err() {
                s.show_toast(ToastKind::Problem, snip_win::share::FAILED);
            } else if !job.finished() {
                s.sharing = Some(job);
            }
        }
    }

    /// One frame: the player's newest frame and the motion, painted where they changed.
    pub fn frame(&self, now: Instant) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.frame(now);
        }
    }

    /// The counter of the test pattern on the frame shown (a test hook).
    #[doc(hidden)]
    pub fn shown_counter(&self) -> Option<u64> {
        let s = self.state.try_borrow().ok()?;
        let t = s.shown_texture.as_ref()?;
        snip_media::texture_counter(&s.renderer.device(), t)
    }

    /// Whether the clip plays (a test hook).
    #[doc(hidden)]
    pub fn is_playing(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.player.as_ref().is_some_and(Player::is_playing))
    }

    /// Whether the sound is off (a test hook).
    #[doc(hidden)]
    pub fn is_muted(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.muted)
    }

    /// The frame shown or sought (a test hook).
    #[doc(hidden)]
    pub fn position_frame(&self) -> u64 {
        self.state.try_borrow().map_or(0, |s| s.position)
    }

    /// Whether trim mode is on (a test hook).
    #[doc(hidden)]
    pub fn is_trimming(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.trim.is_some())
    }

    /// Whether the GIF panel is open (a test hook).
    #[doc(hidden)]
    pub fn gif_panel_open(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.gif_open())
    }

    /// The toast's text showing, if any (a test hook).
    #[doc(hidden)]
    pub fn toast_text(&self) -> Option<String> {
        let s = self.state.try_borrow().ok()?;
        s.toast.as_ref().map(|t| t.text.clone())
    }

    /// Presses GIF panel control `id` as a click would (a test hook).
    #[doc(hidden)]
    pub fn press_gif(&self, id: ControlId) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.gif_act(id, Instant::now());
        }
    }

    /// The Save dialog, the clipboard and Copy's folder the GIF panel uses (a test hook:
    /// tests never touch the real ones unless they mean to).
    #[doc(hidden)]
    pub fn set_gif_seams(&self, seams: GifSeams) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.gif.seams = seams;
        }
    }

    /// Where to press on trim handle `id` and where to let go so it lands on frame `to`,
    /// client pixels (a test hook).
    #[doc(hidden)]
    pub fn trim_drag_points(&self, id: ControlId, to: u64) -> Option<(Point, Point)> {
        let s = self.state.try_borrow().ok()?;
        let (start, end) = s.timeline.handles(s.scale)?;
        let (k0, k1) = s.timeline.trim?;
        let (r, edge) = if id == ControlId::TrimStart {
            (start, k0)
        } else {
            (end, k1)
        };
        let at = timeline_bar(s.layout.timeline, s.frames.max(1), to, None).playhead_x;
        let from = Point {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        };
        Some((
            from,
            Point {
                x: from.x + at - edge,
                y: from.y,
            },
        ))
    }
}

impl Drop for ClipWindow {
    fn drop(&mut self) {
        let hwnd = self.state.borrow().hwnd;
        // SAFETY: our window, on its own thread; the state pointer is cleared first so no
        // message reaches the state while it is freed.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        let mut s = self.state.borrow_mut();
        s.stop_strip();
        // The player's drop waits for its thread: not on this one.
        if s.player.is_some() || s.strip_job.is_some() {
            let closing = Closing {
                player: s.player.take(),
                strip: s.strip_job.take(),
                give_back: s.give_back.take(),
            };
            drop_elsewhere("facet-clip-close", closing);
        }
        s.closing.store(true, Ordering::SeqCst);
        // A trim still running stops, leaving no file; so does a GIF's export.
        if let Some(j) = &s.trim_job {
            j.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(g) = s.gif.panel.as_mut() {
            g.stop_estimate();
            g.cancel_work();
        }
        s.tip = None;
    }
}

/// The work area and scale of the monitor under the pointer.
pub(super) fn cursor_work_area() -> Result<(Rect, u32), WinError> {
    let p = cursor_pos().unwrap_or_default();
    work_area_for(Rect {
        left: p.x,
        top: p.y,
        right: p.x + 1,
        bottom: p.y + 1,
    })
}

/// A client area of `size` centred in `work` under a title bar at `scale`.
pub(super) fn centred_client(size: Size, work: Rect, scale: u32) -> Rect {
    let title = dip_to_px(TITLE_DIP, scale);
    let (w, h) = (size.w as i32, size.h as i32);
    let left = work.left + (work.width() as i32 - w) / 2;
    let top = work.top + (work.height() as i32 - h - title) / 2 + title;
    Rect {
        left,
        top: top.max(work.top + title),
        right: left + w,
        bottom: top.max(work.top + title) + h,
    }
}
