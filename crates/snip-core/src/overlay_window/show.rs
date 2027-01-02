//! Opening the overlay, up to the first picture.

use super::*;

/// The frozen screen and, for a plain copy, the readback queued before the exit fade.
pub(crate) struct CaptureSource {
    pub parts: Retained,
    pub attempt: Option<u64>,
    pub frozen: Frozen,
    pub read: Option<Result<Readback, snip_capture::CaptureError>>,
}

impl From<Frozen> for CaptureSource {
    fn from(frozen: Frozen) -> Self {
        Self {
            parts: None,
            frozen,
            read: None,
            attempt: None,
        }
    }
}

/// Only the focused window without an early frame activates during show. With an
/// early frame, show without activation and let [`snip_win::take_foreground`] switch
/// afterwards so the previous app can release focus without delaying that frame.
fn show_flags(focus: bool, early: bool) -> SET_WINDOW_POS_FLAGS {
    if focus && !early {
        SWP_SHOWWINDOW
    } else {
        SWP_SHOWWINDOW | SWP_NOACTIVATE
    }
}

pub(super) fn post_overlay(hwnd: isize, msg: u32, param: usize) -> bool {
    // SAFETY: posting to a window of this process is allowed from any thread; to
    // a window destroyed since, the call fails harmlessly.
    unsafe {
        PostMessageW(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            msg,
            WPARAM(param),
            LPARAM(0),
        )
        .is_ok()
    }
}

pub(super) fn settled_view<'a>(
    s: &'a Session,
    monitor: Rect,
    backdrop: &'a Backdrop,
) -> OverlayView<'a> {
    static SETTLED: Motion = Motion::SETTLED;
    OverlayView {
        selection: &s.selection,
        bar: &s.bar,
        strip: None,
        focus: None,
        monitor,
        dim: dim_for_theme(s.dark),
        size_label: None,
        dark: s.dark,
        accent: s.accent,
        motion: &SETTLED,
        backdrop,
        transparency: s.transparency,
        exiting: false,
        markup: MarkupView::default(),
    }
}

pub(super) fn prepare_on(
    s: &Session,
    windows: &mut [Window],
    area: Rect,
    strip: Option<&Bar>,
    markup: MarkupView<'_>,
    panel: &str,
    paint: impl Fn(&mut snip_render::Painter<'_>, &Image, &OverlayView<'_>),
) {
    for w in windows {
        let origin = w.monitor.bounds;
        if origin.intersect(&area).is_none() {
            continue;
        }
        let Some(image) = &w.image else { continue };
        let view = OverlayView {
            strip,
            markup,
            ..settled_view(s, origin, &w.backdrop)
        };
        let prepared = w.marks.target.begin().and_then(|mut p| {
            p.translate(-origin.left as f32, -origin.top as f32, |p| {
                paint(p, image, &view)
            });
            p.finish()
        });
        if let Err(e) = prepared {
            warn!("overlay: cannot prepare the {panel}: {e}");
        }
    }
}

/// Looks for another program's notification banner and, when one shows, starts the
/// banner-click hook for the overlay's window `hwnd`, which goes to the overlay through `tx`
/// and [`WM_OVERLAY_BANNER`]. A closed overlay dropped the receiver: the hook goes at once.
fn arm_banner_click(hwnd: isize, tx: &mpsc::Sender<snip_win::BannerClick>) {
    let started = Instant::now();
    let found = snip_win::find_banner();
    let find_us = started.elapsed().as_secs_f64() * 1e6;
    let Some(banner) = found else {
        info!(
            find_us = format!("{find_us:.1}"),
            "overlay: no notification banner on screen"
        );
        return;
    };
    info!(
        pid = banner.pid,
        left = banner.rect.left,
        top = banner.rect.top,
        width = banner.rect.width(),
        height = banner.rect.height(),
        find_us = format!("{find_us:.1}"),
        "overlay: a notification banner is on screen"
    );
    match snip_win::BannerClick::install(&banner, hwnd, BANNER_FEED) {
        Ok(click) => {
            if tx.send(click).is_ok() {
                post_overlay(hwnd, WM_OVERLAY_BANNER, 0);
            }
        }
        Err(e) => warn!("overlay: the notification banner keeps its clicks: {e}"),
    }
}

/// Job sent to the persistent background hidden-window scanner thread.
struct HiddenScanJob {
    monitors: Vec<Rect>,
    hwnd: isize,
    /// Where the scan's result goes; `None`: no scan (the Text extractor).
    tx: Option<mpsc::Sender<Option<snip_win::HiddenWindow>>>,
    /// Arm the banner-click hook first, as it takes well under a millisecond.
    banner: mpsc::Sender<snip_win::BannerClick>,
}

/// Returns a persistent lazy worker thread for `scan_hidden`, avoiding a per-open OS thread
/// spawn while keeping zero idle threads until an overlay actually opens.
fn hidden_scan_worker() -> Option<&'static mpsc::Sender<HiddenScanJob>> {
    static WORKER: OnceLock<Option<mpsc::Sender<HiddenScanJob>>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<HiddenScanJob>();
            let spawned = std::thread::Builder::new()
                .name("hidden-window scan".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        arm_banner_click(job.hwnd, &job.banner);
                        let Some(tx) = job.tx else { continue };
                        let started = Instant::now();
                        let found = snip_win::hidden_window_over_any(&job.monitors);
                        info!(
                            ms = snip_capture::ms(started.elapsed()),
                            found = found.is_some(),
                            "overlay: scanned for windows that hide themselves"
                        );
                        // A closed overlay dropped the receiver: nothing to tell.
                        if tx.send(found).is_ok() {
                            post_overlay(job.hwnd, WM_OVERLAY_HIDDEN, 0);
                        }
                    }
                });
            match spawned {
                Ok(_) => Some(tx),
                Err(e) => {
                    warn!("overlay: cannot start hidden-window scan worker: {e}");
                    None
                }
            }
        })
        .as_ref()
}

impl State {
    #[allow(
        clippy::too_many_arguments,
        reason = "internal session initializer carrying frozen frame, mode, activation and options"
    )]
    pub(super) fn show(
        &mut self,
        mut frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
        extractor: Option<ExtractorOptions>,
        windows_deferred: bool,
    ) -> Result<(), WinError> {
        let started = Instant::now();
        self.show_steps = None;
        // A capture followed the prefix: its raise stays ([`Overlay::raise_ahead`]).
        self.raised_ahead.clear();
        let prepared = self.prepared_bar.take();
        // Cancel any queued or waiting foreground helper retries or restores from an earlier
        // session before reusing these HWNDs.
        self.pending_game_pointer = None;
        self.cancel_foreground_helper(true);
        self.restore_gate.cancel();
        self.exit_restore_pending = None;
        self.restore_revoked = false;
        self.current_session_id = self.current_session_id.wrapping_add(1).max(1);
        let session_id = self.current_session_id;
        self.session_restore_revoke.reset_for_new_session();
        let full_screen_app = self.full_screen_next.take();
        let full_screen_game = self.full_screen_game_next.take();
        let full_screen_open = self.full_screen_open_next.take();
        let zone_game = self.zone_game_next.take();
        let zone_log = self.zone_log_next.take().unwrap_or_default();
        // Showing our own windows can obscure the original foreground.
        let hint = full_screen_game.is_some() || full_screen_app.is_some();
        let Some(opening) = self.begin_pre_show_check(full_screen_open, hint) else {
            self.cancel_before_show(frozen);
            info!(
                "overlay: foreground switched to a foreign app during freeze; cancelling before show"
            );
            return Ok(());
        };
        let Opening {
            bound_foreground,
            over_game,
            game_check_unverified,
            previous_foreground,
            ..
        } = opening;
        let (full_screen_game, full_screen_app) = if over_game {
            (full_screen_game, full_screen_app)
        } else {
            (None, None)
        };
        // Opened by the colour picker's key: no dim, no entrance; the picker replaces the
        // capture bar before the first frame.
        let picker = std::mem::take(&mut self.picker_next) && extractor.is_none();
        // GetCursorPos, which tests replace: a test never depends on where the real pointer is.
        let cursor = (self.pointer_now)();
        let monitor = cursor
            .and_then(|p| self.layout.monitor_at(p))
            .or_else(|| self.layout.monitors().first())
            .cloned()
            .ok_or(failed("overlay: empty layout"))?;
        // The bar is on the monitor under the pointer.
        let video = extractor.is_none() && !picker && self.video_available && self.video_next;
        let mode = if video {
            record::record_mode(mode)
        } else {
            mode
        };
        // The unified shortcut records the pointer's monitor immediately.
        // Opening an overlay first could take focus away from the game.
        if video && self.unified_overlay && mode == Mode::FullScreen {
            self.record_before_show(opening, monitor.bounds, full_screen_app, frozen);
            return Ok(());
        }
        self.await_clean(&mut frozen);
        bind_for_show(
            &mut self.windows,
            |w| &mut w.image,
            |w| {
                w.forget_frames();
                w.fade = None;
                let texture = frozen
                    .texture(w.monitor.id)
                    .ok_or(failed("overlay: no frozen picture for a monitor"))?;
                let image = self.renderer.texture_image(texture)?;
                w.backdrop.clear();
                Ok(image)
            },
            self.capture_excluded,
            &mut self.retire_noted,
        )?;
        // Captured here and logged after Frame 1 paints so synchronous file logging never
        // sits on the hotkey-to-first-frame critical path.
        let freeze_notes = frozen.notes();
        let bar = match extractor {
            Some(o) => extractor_bar(&monitor, o.auto_copy, o.remove_line_breaks, false, false),
            None if picker => color_picker_bar_for(
                &monitor,
                [0; 4],
                self.picker_format,
                self.picker_copy_on_click,
                false,
            ),
            None => {
                let available = self.video_available && !self.unified_overlay;
                let text = self.text.enabled();
                prepared
                    .filter(|_| {
                        !video
                            && !over_game
                            && !game_check_unverified
                            && full_screen_app.is_none()
                            && full_screen_game.is_none()
                    })
                    .and_then(|bar| bar.for_show(&monitor, mode, quick_markup, available, text))
                    .unwrap_or_else(|| {
                        capture_bar(&monitor, mode, quick_markup, available, video, text)
                    })
                    .with_tool_keys(&self.tool_keys, &monitor)
            }
        };
        let reach = dip_to_px(HANDLE_REACH_DIP, monitor.scale_percent);
        let look = *self.system_look.get_or_insert_with(SystemLook::query);
        let animating = self.animations_override.unwrap_or(look.animations);
        let dark = look.dark;
        let transparency = look.transparency_effects && !look.energy_saver;
        let now = Instant::now();
        let bar_window = self
            .windows
            .iter()
            .position(|w| w.monitor.id == monitor.id)
            .unwrap_or(0);
        // The overlay's frames should not wait behind a busy game: the UI thread, the
        // process and the device's GPU work go up while it is open.
        // Taken at the prefix when one led here, else now.
        let boosted_ahead = self.boost_ahead.is_some();
        let Boost {
            priority,
            gpu_priority_before,
            gpu_priority,
        } = match self.boost_ahead.take() {
            Some(boost) => boost,
            None => self.boost(),
        };
        let (process_raised, thread_raised) = priority.raised();
        // MMCSS: `true` with the thread's priority within the task raised, `false` without;
        // the error when the thread could not join the task.
        let mmcss = priority.mmcss();
        let log_open_diag = || {
            for (index, note) in freeze_notes.iter().enumerate() {
                let pointer = note.duplication_pointer;
                info!(
                    monitor = index,
                    method = ?note.method,
                    dda_pointer_updated = pointer.map(|p| p.updated),
                    dda_pointer_separate = pointer.map(|p| p.separate),
                    pointer_drawn_here = pointer.map(|p| p.drawn_here),
                    pointer_in_picture = note.pointer_in_picture,
                    pointer_avoided = note.pointer_avoided,
                    clean_pending = note.clean == CleanPicture::Pending,
                    "overlay freeze"
                );
            }
            info!(
                ?activation,
                gpu_priority,
                boosted_ahead,
                process_raised,
                thread_raised,
                mmcss_task = snip_win::MMCSS_TASK,
                mmcss_high = mmcss.as_ref().ok().copied(),
                mmcss_error = mmcss.as_ref().err().map(|e| e.to_string()),
                "overlay priority"
            );
        };
        // Another program may have set the pointer's shape since the last session.
        self.cursor_set.set(None);
        self.cursor_fresh.set(false);
        self.shown_pointer = None;
        self.shown_pointer_ms = None;
        let session_mode = match extractor {
            Some(options) => SessionMode::Extractor {
                options,
                return_to_snip: None,
            },
            None if video => SessionMode::Record {
                instant_record: self.unified_overlay,
                saved_quick_markup: quick_markup,
            },
            None => SessionMode::Snip {
                quick_markup,
                unified_overlay: self.unified_overlay,
            },
        };
        let mut markup = Markup::new(self.layout.virtual_bounds(), self.markup_style);
        // The Text extractor has no tools: a press inside its area never draws.
        if !matches!(session_mode, SessionMode::Extractor { .. }) {
            markup.start_from(&self.tools);
        }
        markup.set_text_tools(text_tools_for(self.text.enabled()));
        markup.set_pins(self.pins);
        markup.set_record_action(session_mode.record_action(self.video_available, mode));
        markup.set_video(video);
        markup.set_record_sound(self.record_sound.0, self.record_sound.1);
        self.last_hidden_scan_clear = false;
        let magnetic = if self.magnetic_edges {
            MagneticState::for_windows(&windows, &self.layout, windows_deferred)
        } else {
            MagneticState::default()
        };
        // Never activate or take foreground for an unverified game hint (invalid/0 or Facet
        // handle): decline foreground acquisition until a verified game HWND is bound.
        let activation = if game_check_unverified {
            Activation::Unfocused
        } else {
            activation
        };
        let unfocused = activation == Activation::Unfocused;
        markup.enable_labels(!unfocused);
        let shell_before = (!unfocused && !self.test_mode && previous_foreground != 0)
            .then(|| snip_win::shell_surface_of(previous_foreground))
            .flatten();
        // When opening under a shell surface (Start, Search, Quick Settings), hold the dim
        // and capture bar back at Stage::Before until the live surface snaps away, so the
        // entire desktop including the frozen shell surface dims together instead of leaving
        // a bright cutout that pops dark.
        let defer_entrance = shell_before.is_some();
        let ctrl_at_open = (self.ctrl_now)();
        self.mouse_ctrl = ctrl_at_open;
        let monitor_hz = self.monitor_hz;
        let bar_refresh = self
            .windows
            .get_mut(bar_window)
            .and_then(|w| w.refresh_hz(monitor_hz))
            .filter(|hz| hz.is_finite() && *hz > 0.0)
            .map(|hz| Duration::from_secs_f64(1.0 / hz));
        let marks_lead = bar_refresh.map_or(Duration::from_micros(4_167), |d| {
            d.clamp(Duration::from_micros(2_000), Duration::from_micros(5_000))
        });
        let frame_period = bar_refresh.map_or(Duration::from_micros(4_167), |d| {
            d.clamp(Duration::from_micros(2_000), Duration::from_micros(16_667))
        });
        self.session = Some(Session {
            selection: Selection::new(mode, self.layout.clone(), windows, reach),
            screenshot_pointer: frozen.pointer_at(),
            frozen: Some(frozen),
            bar,
            markup,
            mode: session_mode,
            picker_dim: None,
            picker_leaving: None,
            tip: Tip::default(),
            access: AccessKeys::default(),
            lens: LensMotion::new(self.lens_zoom, animating),
            magnetic,
            zones: ZoneHover::opened(cursor).over_game(zone_game),
            zone_log,
            loupe_pace: loupe::Pace::default(),
            ctrl: loupe::CtrlHold::opened(ctrl_at_open, Instant::now()),
            nudged_until: None,
            lens_pointer: None,
            keyboard_corner: loupe::KeyCorner::default(),
            lens_timer: None,
            wheel_part: 0,
            ctrl_hint_shown: false,
            label_shown: Presence::shown_at_once(TIP, animating),
            hint: None,
            hint_leaving: None,
            crumb_glide: None,
            armed: false,
            feedback_at: None,
            start_over: None,
            scan: Scan::default(),
            extraction: Extraction::default(),
            toast: None,
            copied: CopiedCheck::default(),
            copying_text: None,
            notice: None,
            hidden: None,
            hidden_scan: None,
            hidden_scan_clear: false,
            copy_exit_pending: false,
            drag_read: None,
            banner_rx: None,
            banner_click: None,
            wheel_sink: None,
            fed_press: false,
            popup_open: false,
            hover_time: look.hover_time,
            focus: None,
            flyout_focus: None,
            press: None,
            markup_at: None,
            ink: None,
            bar_window,
            pacing: Some(FadeFrames::default()),
            drag: None,
            trace: FrameTrace::for_session(vblank_guard::qpc_freq()),
            highlight: DragFrames::default(),
            highlight_timing: HighlightTiming::default(),
            highlight_whole: 0,
            hover_latched: 0,
            highlight_shown: None,
            #[cfg(feature = "test-hooks")]
            copy_ignored: false,
            stage: if (animating || defer_entrance) && !picker {
                Stage::Before
            } else {
                Stage::Settled
            },
            animations: animating,
            motion: BarAnimations::new(animating),
            marks_motion: SelectionAnimations::new(animating),
            marks_lead,
            frame_period,
            #[cfg(test)]
            first_bar_paint_at: None,
            last_marks_at: None,
            flyout_looks: FlyoutLooks::new(animating),
            dark,
            accent: look.accent,
            transparency,
            activation,
            shown_over: 0,
            had_focus: false,
            _priority: priority,
            gpu_priority_before,
            shell: ShellCheck::Idle,
            shell_anim: None,
            windows_hidden: false,
            deferred_times: None,
            post_show_pending: false,
            handover: None,
            cursor_trap: (activation == Activation::Unfocused)
                .then(cursor_trap::CursorTrap::default),
            last_pointer: cursor,
            windows_deferred,
            hug: None,
            card_trees: Vec::new(),
            captured_parts: None,
            card_picture: None,
            full_screen_app,
            full_screen_game,
            open_full_screen_app: (bound_foreground, over_game),
            restore_over_game: over_game,
            game_check_unverified,
            session_id,
            restore_allowed: true,
            clock_boost: None,
        });
        // The dim waits to rise, or is there at once when it does not. The marks (the
        // capture bar) are there at once, as Snipping Tool's bar: they do not
        // ride the dim's entrance, only its exit. Until a frame of this capture's is
        // presented on the shown window they are held at 0: the layer still holds the last
        // capture's frame, its selection and bars, which the window would show as it
        // appears ([`Window::veiled`]). `commit_pending` coalesces these property updates
        // with `paint_hidden()`'s single `Commit()` per window.
        if picker {
            self.open_picker_by_key(cursor);
        }
        let base_dim = dim_for_theme(dark);
        for w in &mut self.windows {
            w.stack.set_dim_theme(dark)?;
            w.backdrop.set_dim(base_dim);
            w.stack.set_dim(if animating || defer_entrance || picker {
                0.0
            } else {
                1.0
            })?;
            // Keep marks veiled at 0 until Frame 1 finishes drawing on the GPU and unveils
            // atomically with `fade_dim_begun`: setting marks to 1 before `SetWindowPos`
            // lets DWM latch the empty cleared buffer for one extra refresh (+3-4 ms).
            w.stack.set_marks(0.0)?;
            w.commit_pending = true;
            w.veiled = true;
            w.unveil_tries = 0;
            w.unveil_waited = Duration::ZERO;
        }
        // Before the windows appear only what a hidden window keeps is painted: the picture
        // into its surface, and the dim's bands. The marks layer, a flip-model swap chain,
        // shows nothing presented while its window is hidden: its first frame is painted once the windows are visible.
        self.paint_hidden()?;
        if let Some(s) = &mut self.session {
            s.pacing = animating.then(|| FadeFrames::shown_at(started));
            // What the thread does between the entrance's frames, for its log.
            if animating {
                crate::turn_watch::start();
            }
        }
        let focus_window = self
            .windows
            .iter()
            .find(|w| w.monitor.id == monitor.id)
            .or_else(|| self.windows.first())
            .map(|w| w.hwnd);
        let showing = Instant::now();
        // When opening over a shell surface while shortcut modifiers (Win/Ctrl/Alt) are still
        // held, keep the already-painted overlay windows hidden until the modifiers release
        // and Esc is about to go: showing the frozen Start/Search picture behind live Start
        // causes its translucent Acrylic backdrop to double-composite and brighten for the
        // entire key-hold duration.
        let mut deferred_show = false;
        if defer_entrance
            && snip_win::shortcut_modifiers_held()
            && let Some(target) = focus_window
        {
            // SAFETY: our own window; hidden windows still receive WM_TIMER.
            if unsafe { SetTimer(Some(target), SHELL_TIMER, shell::DISMISS_EVERY_MS, None) } != 0 {
                deferred_show = true;
                if let Some(s) = self.session.as_mut() {
                    s.activation = Activation::Unfocused;
                    s.markup.enable_labels(false);
                    s.shown_over = bound_foreground;
                    s.shell = ShellCheck::Pending {
                        target: target.0 as isize,
                    };
                    s.windows_hidden = true;
                    s.post_show_pending = true;
                }
                info!(
                    surface = shell_before.map(snip_win::ShellSurface::name),
                    "overlay: keeping windows hidden until shortcut modifiers release over shell surface"
                );
            }
        }
        let mut foreground_at = showing;
        let mut hold_entrance = deferred_show;
        // Focused with no shell surface in front: the first visible frame goes before the
        // foreground switch: nothing in that frame depends on the switch (the focus only
        // feeds the watch, the cursor clip and the shell surface's held entrance). Its
        // entrance can't be held then: only a shell surface holds it.
        let mut early = !deferred_show && !unfocused && shell_before.is_none();
        // What the first frame's selection made of the pointer, when learned before the
        // foreground switch but held until after it.
        let mut first_outcome = None;
        // When the first visible frame's work began and when it was presented.
        let mut painted_at = None;
        // When the foreground switch began, and whether the show had activated the overlay
        // and the switch went to the helper thread, for the log.
        let mut switch_at = showing;
        let (mut activated_in_show, mut fg_on_helper) = (false, false);
        let mut set_cursor_ms = 0.0;
        if !deferred_show {
            // Prime this thread's cursor shape while the overlay windows are still hidden and
            // before the helper foreground switch starts, so `SetCursor` runs ahead of
            // `SetWindowPos` and `foreground_on_helper` (suspected cause of 6 to 17 ms
            // `set_cursor_ms` spikes in logs). Once Windows hands the pointer to the overlay,
            // the thread queue already holds our shape, and `WM_SETCURSOR` updates it on
            // subsequent moves. Left until after the first frame where that decides the shape.
            if !self.first_frame_sets_shape(mode) {
                let cursor_at = Instant::now();
                let _ = self.set_cursor_at(cursor);
                set_cursor_ms = snip_capture::ms(cursor_at.elapsed());
            }
            let mut shell_anim = shell_before.and_then(|_| {
                snip_win::suppress_client_area_animation().map(ShellAnimHold::while_dismissing)
            });
            for w in &mut self.windows {
                set_ex_style(w.hwnd, unfocused, false);
                let b = w.monitor.bounds;
                let focus = !unfocused && Some(w.hwnd) == focus_window;
                let mut show_flags = show_flags(focus, early);
                if w.placed == Some(b) {
                    show_flags |= SWP_NOMOVE | SWP_NOSIZE;
                }
                if !self.test_mode {
                    // SAFETY: our own window.
                    unsafe {
                        SetWindowPos(
                            w.hwnd,
                            Some(HWND_TOPMOST),
                            b.left,
                            b.top,
                            b.right - b.left,
                            b.bottom - b.top,
                            show_flags,
                        )
                    }
                    .map_err(win("SetWindowPos"))?;
                    w.placed = Some(b);
                }
            }
            foreground_at = Instant::now();
            if early {
                let outcome = self.first_outcome(cursor, mode);
                if matches!(outcome, Outcome::None | Outcome::Redraw) {
                    let from = foreground_at;
                    self.begin_entrance(now)?;
                    self.first_visible_frame(outcome, true)?;
                    painted_at = Some((from, Instant::now()));
                } else {
                    // An outcome that ends the session or starts something (Full screen
                    // with Quick markup off copies, in combined capture mode's Record it
                    // starts recording) waits for the foreground switch, as in the old
                    // order: ended before it, the session would never learn `shown_over`
                    // and `had_focus`, and the switch would hand the focus to the hidden
                    // overlay instead of giving it back to the program it opened over.
                    early = false;
                    first_outcome = Some(outcome);
                }
            }
            switch_at = Instant::now();
            let live_fg = (self.foreground)();
            // A switch while showing the windows invalidates the frozen picture.
            if over_game && self.front(bound_foreground, live_fg) == Front::Foreign {
                self.cancel_foreign_loss();
                return Ok(());
            }
            activated_in_show = focus_window.is_some_and(|t| live_fg == t.0 as isize);
            // An unverified game hint authorizes neither a helper nor an inline
            // take. Only desktop may fall back inline without blocking on a game.
            let request = !unfocused && !game_check_unverified && !activated_in_show;
            let on_helper = request
                && (early || over_game)
                && focus_window.is_some_and(|t| {
                    self.queue_foreground_on_helper(
                        t,
                        bound_foreground,
                        Instant::now(),
                        1,
                        ForegroundPurpose::Show,
                        over_game,
                    )
                });
            fg_on_helper = on_helper;
            // Recheck a game before releasing its clip. Desktop activation needs no extra lookup.
            let had_focus = if over_game {
                activated_in_show
                    && self.accept_game_focus(bound_foreground, None, ForegroundPurpose::Show)
            } else if !game_check_unverified
                && (activated_in_show
                    || (request
                        && !on_helper
                        && focus_window.is_some_and(|t| (self.take_foreground)(t.0 as isize))))
            {
                self.release_clip_on_focus();
                true
            } else {
                false
            };
            if self.session.is_none() {
                return Ok(());
            }
            if let Some(s) = self.session.as_mut() {
                s.shown_over = bound_foreground;
                // Refused the foreground it asked for: a shell surface (Start...) may be up,
                // above the overlay. The timer's first tick looks, off the first frame's path.
                if !had_focus
                    && !on_helper
                    && !unfocused
                    && !over_game
                    && !self.test_mode
                    && let Some(target) = focus_window
                {
                    if arm_shell_check(s, target) {
                        s.shell_anim = shell_anim.take();
                        hold_entrance = defer_entrance;
                    }
                } else if let Some(mut hold) = shell_anim.take()
                    && let Some(target) = focus_window
                {
                    let settle_now = Instant::now();
                    hold.settle_from(settle_now);
                    let ms = hold.remaining_ms(settle_now).unwrap_or(1);
                    s.shell_anim = Some(hold);
                    // SAFETY: our own window; no callback, so WM_TIMER is posted to it.
                    if unsafe { SetTimer(Some(target), SHELL_TIMER, ms, None) } == 0 {
                        s.shell_anim = None;
                    } else {
                        info!(
                            surface = shell_before.map(snip_win::ShellSurface::name),
                            settle_ms = ms,
                            "overlay: suppressed client-area animations for direct shell-surface dismissal"
                        );
                    }
                }
            }
            if over_game && request && !on_helper {
                warn!(
                    "overlay: could not enqueue game foreground switch on helper; falling back to hook keys"
                );
                self.fallback_to_unfocused();
            }
        }
        // Now the dim rises (unless held at Stage::Before while a shell surface dismisses):
        // the next frames paint both layers, and the compositor fades the dim in as each
        // window has presented them ([`State::paint_windows`]).
        if !hold_entrance && !early {
            self.begin_entrance(now)?;
        }
        let foreground_done = Instant::now();
        if let Some(first) = self.windows.first() {
            // SAFETY: our own window; no callback, so WM_TIMER is posted to it. If it fails,
            // only the watch is missing; the system events still close the overlay.
            unsafe { SetTimer(Some(first.hwnd), WATCH_TIMER, WATCH_EVERY_MS, None) };
        }
        if !early {
            // A deferred show learns where the pointer is too; its frame comes later.
            let paint = self.session.is_some() && !deferred_show;
            let outcome = match first_outcome {
                Some(outcome) => outcome,
                None => self.first_outcome(cursor, mode),
            };
            self.first_visible_frame(outcome, paint)?;
            if paint {
                painted_at = Some((foreground_done, Instant::now()));
            }
        }
        if let (Some(_), false, Some((paint_from, presented))) =
            (&self.session, deferred_show, painted_at)
        {
            let present = self.presenting;
            let painted = presented.saturating_duration_since(paint_from);
            // The shape for where the pointer is by now, only when it differs from the one set:
            // it may have moved since the show began, and the first frame's selection may have
            // put a handle or a toolbar under it ([`State::first_frame_sets_shape`]).
            let fix_at = Instant::now();
            let final_cursor = (self.pointer_now)().or(cursor);
            if let Some(shape) = self.shape_at(final_cursor)
                && self.cursor_set.get() != Some(shape)
            {
                let _ = self.apply_cursor(shape);
            }
            set_cursor_ms += snip_capture::ms(fix_at.elapsed());
            let bars_at = Instant::now();
            // Its log line (two more pointer reads) waits for the posted bars message and
            // names the shape last applied.
            self.shown_pointer = Some(self.cursor_set.get());
            // Now the windows show: made ahead, the menu's first frame and the toolbar's do
            // not wait for their backdrops. In live sessions defer this via a posted message
            // so Frame 1 and any immediate pointer input are never held up by bar warm-up.
            self.schedule_prepare_bars();
            let ms =
                |from: Instant, to: Instant| snip_capture::ms(to.saturating_duration_since(from));
            let rounded = |ms: f64| (ms * 10_000.0).round() / 10_000.0;
            let unveil_pending = self.windows.iter().any(|w| w.veiled && w.unveil_tries > 0);
            let bars_ms = snip_capture::ms(bars_at.elapsed());
            let total_ms = snip_capture::ms(started.elapsed());
            // Keep the summary fields and order stable for uselog and probes.
            info!(
                setup_ms = rounded(ms(started, showing)),
                show_windows_ms = rounded(ms(showing, foreground_at)),
                take_foreground_ms = rounded(ms(switch_at, foreground_done)),
                paint_ms = rounded(snip_capture::ms(painted.saturating_sub(present))),
                present_ms = rounded(snip_capture::ms(present)),
                unveil_wait_ms = rounded(snip_capture::ms(self.unveil_wait)),
                unveil_pending,
                bars_ms = rounded(bars_ms),
                set_cursor_ms = rounded(set_cursor_ms),
                total_ms = rounded(total_ms),
                first_frame_ms = rounded(ms(started, presented)),
                first_frame_early = early,
                activated_in_show,
                foreground_on_helper = fg_on_helper,
                ?activation,
                "overlay: shown, step by step"
            );
            self.show_steps = Some(ShowSteps {
                activated_in_show,
                foreground_on_helper: fg_on_helper,
            });
            log_open_diag();
            // Raw input once the first frame is up: `RIDEV_INPUTSINK` while unfocused to
            // catch a foreground game pinning the cursor, otherwise foreground-only for the
            // slow pointer.
            let now_unfocused = self
                .session
                .as_ref()
                .is_some_and(|s| s.activation == Activation::Unfocused);
            if now_unfocused {
                self.start_cursor_trap_raw_input();
                self.sync_wheel_sink();
            } else {
                self.start_slow_pointer();
            }
            self.scan_hidden();
            self.boost_clock();
            self.watch_from_show(cursor, Instant::now());
        } else {
            log_open_diag();
        }
        Ok(())
    }

    /// The entrance starts (unless held at [`Stage::Before`] while a shell surface
    /// dismisses): the next frames paint both layers, and the compositor fades the dim in as
    /// each window has presented them ([`State::paint_windows`]). Without animations the dim
    /// is there at once.
    fn begin_entrance(&mut self, now: Instant) -> Result<(), WinError> {
        let snap_dim = self
            .session
            .as_mut()
            .is_some_and(|s| s.stage == Stage::Before && s.start_entrance(now));
        if snap_dim {
            for w in &mut self.windows {
                w.stack.set_dim(1.0)?;
                w.commit_pending = true;
            }
        }
        Ok(())
    }

    /// Before the first visible frame of a show: the selection learns where the pointer is
    /// (`cursor`; Window mode lights up the window under it, Full screen mode selects its
    /// monitor at once). The outcome goes to [`State::first_visible_frame`].
    fn first_outcome(&mut self, cursor: Option<Point>, mode: Mode) -> Outcome {
        self.presenting = Duration::ZERO;
        self.unveil_wait = Duration::ZERO;
        // `Outcome::Redraw` needs no extra `redraw()`: the first frame's paint paints it.
        let mut outcome = Outcome::Redraw;
        if let (Some(p), Some(s)) = (cursor, self.session.as_mut()) {
            outcome = s.selection.on_pointer(Pointer::Move(p));
            s.note_window_hover();
            if mode == Mode::FullScreen {
                outcome = s.selection.set_mode(Mode::FullScreen);
            }
        }
        outcome
    }

    /// The first visible frame of a show: the selection's `outcome`
    /// ([`State::first_outcome`]) applies, and with `paint` the frame is painted and
    /// presented, its presents timed into [`State::presenting`] and [`State::unveil_wait`].
    fn first_visible_frame(&mut self, outcome: Outcome, paint: bool) -> Result<(), WinError> {
        if outcome != Outcome::Redraw {
            self.apply(outcome);
        }
        if paint && self.session.is_some() {
            self.paint()?;
        }
        Ok(())
    }

    /// Once the first frame is up, off this thread: whether another program's window over
    /// a monitor hides itself from screenshots, so the frozen picture shows what is behind
    /// it (or black) there ([`snip_win::hidden_window_over_any`], a few ms). The result
    /// comes back to the first window ([`WM_OVERLAY_HIDDEN`], [`State::take_hidden`]). Not
    /// for the Text extractor, nor in tests. Uses one lazy persistent worker thread, which
    /// first looks for another program's notification banner ([`arm_banner_click`]; for the
    /// Text extractor too).
    pub(super) fn scan_hidden(&mut self) {
        let Some(first) = self.windows.first() else {
            return;
        };
        let Some(s) = &mut self.session else { return };
        let hidden = !s.is_extractor();
        if self.test_mode {
            return;
        }
        let Some(worker) = hidden_scan_worker() else {
            warn!("overlay: cannot scan for windows that hide themselves: worker unavailable");
            return;
        };
        let monitors: Vec<Rect> = self.layout.monitors().iter().map(|m| m.bounds).collect();
        let hwnd = first.hwnd.0 as isize;
        let tx = hidden.then(|| {
            let (tx, rx) = mpsc::channel();
            s.hidden_scan = Some(rx);
            tx
        });
        // Presses on another program's notification banner go to the overlay
        // ([`snip_win::BannerClick`]).
        let (banner, rx) = mpsc::channel();
        s.banner_rx = Some(rx);
        let job = HiddenScanJob {
            monitors,
            hwnd,
            tx,
            banner,
        };
        if worker.send(job).is_err() {
            warn!("overlay: cannot queue hidden-window scan");
            s.hidden_scan = None;
            s.banner_rx = None;
        }
    }

    /// The scan for windows that hide themselves is in ([`WM_OVERLAY_HIDDEN`]): the notice
    /// names the one found. A message for an overlay closed since finds no result.
    pub(super) fn take_hidden(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some(Ok(found)) = s.hidden_scan.as_ref().map(mpsc::Receiver::try_recv) else {
            return;
        };
        s.hidden_scan = None;
        s.hidden_scan_clear = found.is_none();
        self.hidden_found(found);
    }

    /// The banner-click hook is in ([`WM_OVERLAY_BANNER`]): kept until the session ends. A
    /// message for an overlay closed since finds no hook.
    pub(super) fn take_banner(&mut self) {
        let Some(s) = &mut self.session else { return };
        if let Some(Ok(click)) = s.banner_rx.as_ref().map(mpsc::Receiver::try_recv) {
            s.banner_rx = None;
            s.banner_click = Some(click);
        }
    }

    /// What the scan for windows that hide themselves `found`: the notice under the capture
    /// bar names it from the next frame, coming in as a toast does.
    pub(super) fn hidden_found(&mut self, found: Option<snip_win::HiddenWindow>) {
        let Some(found) = found else { return };
        let Some(s) = &mut self.session else { return };
        let black = found.hides == snip_win::Hides::Black;
        warn!(
            pid = found.pid,
            black, "overlay: a window over the screen hides itself from screenshots"
        );
        let name = snip_render::hidden_window_name(&found.name, found.titled);
        s.hidden = Some(extractor::NoticeSays::hidden(
            snip_render::hides_itself_line(&name, black),
        ));
        self.redraw();
    }

    /// Before `frozen` shows, when a monitor's pointer-free picture is still being captured
    /// from the live screen ([`Frozen::clean_pending`]): the windows are left out of
    /// captures, so that capture does not hold them, and the worker tells the first window
    /// when the picture is in ([`State::take_clean`]). Where they cannot be left out, the
    /// picture is waited for before anything shows, as when the freeze waited for it.
    /// Once left out, the windows stay so until they are retired ([`State::hide`]).
    fn await_clean(&mut self, frozen: &mut Frozen) {
        if !frozen.clean_pending() {
            return;
        }
        if !self.exclude_from_capture() {
            let started = Instant::now();
            frozen.settle();
            info!(
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "overlay: the windows cannot be left out of captures; waited for the \
                 pointer-free picture"
            );
            return;
        }
        if let Some(first) = self.windows.first() {
            let hwnd = first.hwnd.0 as isize;
            frozen.notify_clean(move || {
                post_overlay(hwnd, WM_OVERLAY_CLEAN, 0);
            });
        }
    }

    /// Leaves every window out of captures (`WDA_EXCLUDEFROMCAPTURE`, Windows 10 2004 and
    /// later, so Windows 11 has it), for the rest of its life: it is never set back
    /// to `WDA_NONE` (after that, other programs' XAML pop-ups stopped opening
    /// until Facet ended), but retired once hidden ([`State::hide`]). False when a window
    /// refused; those that took it are retired all the same. False, touching nothing, with
    /// the demo switch on ([`State::show_chrome`]).
    fn exclude_from_capture(&mut self) -> bool {
        if self.show_chrome {
            return false;
        }
        let mut all = true;
        for w in &self.windows {
            let ok = snip_win::leave_out_of_captures_unless(w.hwnd, false);
            self.capture_excluded |= ok;
            all &= ok;
        }
        all
    }

    /// Check for clean pictures on [`WM_OVERLAY_CLEAN`] and on the watch timer.
    /// After a replacement, rebuild the image, bar backdrops and shadows, then repaint
    /// the monitor once. Windows stay out of captures until [`State::hide`].
    pub(super) fn take_clean(&mut self) {
        self.swap_clean(None);
    }

    /// Wait for any monitor that can still change the colour being picked.
    /// Other monitors may still deliver pictures after this click.
    pub(super) fn settle_clean(&mut self, sample: Rect) {
        let started = Instant::now();
        self.swap_clean(Some(sample));
        info!(
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "overlay: waited for the pointer-free picture"
        );
    }

    /// Replace the first pictures with the replies in, waiting only for a pick.
    fn swap_clean(&mut self, wait_for: Option<Rect>) {
        let Some(s) = &mut self.session else { return };
        let Some(frozen) = &mut s.frozen else {
            return;
        };
        let request = if let Some(sample) = wait_for {
            CleanRequest::WaitIn(sample)
        } else {
            // An idle watch tick may pick up a reply, but only a blocked read
            // can give up on an empty slot.
            let needed = if let MagneticPixels::Waiting(bounds) = s.magnetic.pixels {
                Some(bounds)
            } else if matches!(s.scan.reading, Some(scan::ScanRead::Pending(_))) {
                s.scan.region.as_ref().map(Region::bounds)
            } else {
                None
            };
            CleanRequest::Poll(needed)
        };
        let settled = frozen.refresh_display(request, |id, texture| {
            let Some(w) = self.windows.iter_mut().find(|w| w.monitor.id == id) else {
                return true;
            };
            match self.renderer.texture_image(texture) {
                Ok(image) => {
                    w.image = Some(image);
                    true
                }
                Err(e) => {
                    info!(
                        "overlay: cannot bind the pointer-free picture, keeping the surface: {e}"
                    );
                    false
                }
            }
        });
        if settled.is_empty() {
            return;
        }
        let mut restart = false;
        let redact = s.scan.shared.redact_when_ready;
        let mut replaced = false;
        // The colour picker reads the frozen screen itself, shown or not.
        let mut swapped_any = false;
        for (index, note) in frozen.notes().iter().enumerate() {
            if !settled.contains(&note.monitor) {
                continue;
            }
            let clean = note.clean;
            let swapped = matches!(clean, CleanPicture::Replaced(_));
            swapped_any |= swapped;
            if swapped {
                let monitor = frozen.layout().monitors()[index].bounds;
                let mut invalidate = |bounds| {
                    restart |=
                        invalidate_analysis(&mut s.magnetic, &mut s.scan, &mut self.text, bounds);
                };
                if let Some(snip_capture::CleanFit::Pointer(parts)) = note.clean_fit {
                    for part in parts.into_iter().filter(|r| !r.is_empty()) {
                        invalidate(part.translate(monitor.left, monitor.top));
                    }
                } else {
                    invalidate(monitor);
                }
            }
            info!(
                monitor = index,
                method = ?note.method,
                clean_ms = clean.ms(),
                replaced = swapped,
                fit = ?note.clean_fit,
                pointer_in_picture = note.pointer_in_picture,
                "overlay clean picture"
            );
            if swapped
                && let Some(w) = self
                    .windows
                    .iter_mut()
                    .find(|w| w.monitor.id == note.monitor)
            {
                let part =
                    paint::clean_area(w.picture_shown, w.picture.is_surface(), note.clean_fit);
                w.backdrop.clear();
                w.forget_frames();
                w.picture_part = part;
                replaced = true;
            }
        }
        if restart {
            s.copying_text = None;
            s.markup.set_scanning(false);
            s.extraction.scan_ended(Instant::now(), s.animations);
            if s.is_extractor() {
                self.extract();
            } else if s.markup.scan_text_on() || redact {
                self.start_scan();
                if redact && let Some(s) = &mut self.session {
                    s.scan.shared.redact_when_ready = s.scan.reading.is_some();
                }
            }
        }
        self.poll_panels();
        if swapped_any && let Some(s) = self.session.as_mut() {
            // The magnifier stays where it is, showing the new pixels.
            let at = (self.pointer_now)().filter(|p| !over_capture_bar(s, *p));
            let (mode, frozen) = (&mut s.mode, s.frozen.as_ref());
            if let (SessionMode::Picker { picker, .. }, Some(frozen)) = (mode, frozen) {
                picker.reread(frozen, &self.layout, at);
                picker::show_live(s);
                if !replaced {
                    self.redraw();
                }
            }
        }
        if replaced {
            self.redraw();
            let pressed = self.session.as_ref().is_some_and(|s| s.press.is_some());
            if !pressed && let Err(e) = self.prepare_bars() {
                info!("overlay: preparing the bars failed: {e}");
            }
        }
    }
}
