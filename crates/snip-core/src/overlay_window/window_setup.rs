//! The overlay's own windows: made, placed, rebuilt, warmed and destroyed.

use super::*;

/// Windows appearance, interaction and energy saver settings cached across captures
/// until a system broadcast invalidates them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SystemLook {
    pub(super) dark: bool,
    pub(super) accent: [u8; 4],
    pub(super) transparency_effects: bool,
    pub(super) energy_saver: bool,
    pub(super) animations: bool,
    pub(super) hover_time: Duration,
}

impl SystemLook {
    pub(super) fn query() -> SystemLook {
        let dark = snip_win::is_dark_mode();
        SystemLook {
            dark,
            accent: snip_render::contrast::accent_for_theme(dark),
            transparency_effects: snip_win::transparency_effects_enabled(),
            energy_saver: snip_win::energy_saver_on(),
            animations: snip_win::animations_enabled(),
            hover_time: snip_win::mouse_hover_time(),
        }
    }
}

/// Install each monitor's image before constructing the session.
pub(super) fn bind_for_show<W>(
    windows: &mut [W],
    slot: impl Fn(&mut W) -> &mut Option<Image>,
    mut prepare: impl FnMut(&mut W) -> Result<Image, WinError>,
    excluded: bool,
    retire_noted: &mut bool,
) -> Result<(), WinError> {
    let result = windows.iter_mut().try_for_each(|w| {
        let image = prepare(w)?;
        *slot(w) = Some(image);
        Ok(())
    });
    if result.is_err() {
        // There is no session to hide on this failure. Release any earlier
        // bindings and retire windows excluded by await_clean.
        for w in windows {
            *slot(w) = None;
        }
        *retire_noted |= excluded;
    }
    result
}

/// Run every release before deciding whether to submit the batch to DirectComposition.
pub(super) fn commit_idle_releases(
    results: [Result<bool, WinError>; 4],
    commit: impl FnOnce() -> Result<(), WinError>,
) {
    // Surface trims are batched too. A layer can fail after releasing
    // some of its surfaces, so only skip an entirely untouched batch.
    if results.into_iter().any(|r| r.unwrap_or(true)) {
        let _ = commit();
    }
}

/// The style of the overlay's windows: [`snip_win::COVER_STYLE`], a hidden caption, so a
/// focused overlay is never taken for a full-screen game and a variable-refresh display keeps
/// its rate; [`window_proc`] answers `WM_NCCALCSIZE` with
/// [`snip_win::hidden_caption`]. The test pattern's full-screen video window shares it.
const OVERLAY_STYLE: WINDOW_STYLE = snip_win::COVER_STYLE;

pub(super) fn register_class() {
    // Without a class cursor, WM_SETCURSOR left to DefWindowProc (no session, or the state
    // busy) keeps the previous program's shape, which may be none at all.
    let class = WNDCLASSEXW {
        lpfnWndProc: Some(window_proc),
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: The class name and procedure live for the program.
    let _ = unsafe { snip_win::register_class(class, false, "GetModuleHandleW", None) };
}

pub(super) fn window_at(p: Point) -> HWND {
    // SAFETY: a plain query.
    unsafe { WindowFromPoint(POINT { x: p.x, y: p.y }) }
}

/// Releases any active `ClipCursor` confinement rectangle.
pub(super) fn release_cursor_clip() {
    // SAFETY: plain call; passing `None` frees any cursor clip rectangle.
    let _ = unsafe { ClipCursor(None) };
}

/// Sets `WS_EX_NOACTIVATE` and `WS_EX_TRANSPARENT` on `hwnd` in a single `GWL_EXSTYLE`
/// round-trip, skipping `SetWindowLongPtrW` entirely when the bits already match.
pub(super) fn set_ex_style(hwnd: HWND, no_activate: bool, click_through: bool) {
    let na = WS_EX_NOACTIVATE.0 as isize;
    let ct = WS_EX_TRANSPARENT.0 as isize;
    let bits = (if no_activate { na } else { 0 }) | (if click_through { ct } else { 0 });
    update_ex_style(hwnd, na | ct, bits);
}

fn update_ex_style(hwnd: HWND, mask: isize, bits: isize) {
    // SAFETY: our own window, on its thread; plain values.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let wanted = (style & !mask) | bits;
        if wanted != style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
        }
    }
}

/// Gives `hwnd` the `WS_EX_NOACTIVATE` style, or takes it away: a window with it is not
/// activated by a click (with `WM_MOUSEACTIVATE` answered `MA_NOACTIVATE`).
pub(super) fn set_no_activate(hwnd: HWND, on: bool) {
    let flag = WS_EX_NOACTIVATE.0 as isize;
    update_ex_style(hwnd, flag, if on { flag } else { 0 });
}

impl State {
    pub(super) fn set_windows_no_activate(&self, on: bool) {
        if !self.test_mode {
            for w in &self.windows {
                set_no_activate(w.hwnd, on);
            }
        }
    }
}

/// Restores foreground to `hwnd` when it is still a valid, non-minimised window.
pub(crate) fn restore_foreground_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let target = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: plain Win32 validity and foreground calls; invalid or vanished handles fail
    // harmlessly.
    unsafe {
        if IsWindow(Some(target)).as_bool() && !IsIconic(target).as_bool() {
            let _ = SetForegroundWindow(target);
        }
    }
}

/// `SetWindowPos` on `hwnd`, topmost over `at` with `flags`. True when it worked.
pub(super) fn place_window(hwnd: HWND, at: Rect, flags: SET_WINDOW_POS_FLAGS) -> bool {
    // SAFETY: our own window, on its thread; plain values.
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            at.left,
            at.top,
            at.right - at.left,
            at.bottom - at.top,
            flags,
        )
    }
    .is_ok()
}

/// Whether `hwnd` is shown (`IsWindowVisible`).
pub(super) fn window_shown(hwnd: HWND) -> bool {
    // SAFETY: a plain query on our own window.
    unsafe { IsWindowVisible(hwnd) }.as_bool()
}

impl State {
    pub(super) fn make_windows(&mut self, ptr: isize) -> Result<(), WinError> {
        // SAFETY: plain call.
        let instance = unsafe { GetModuleHandleW(None) }.map_err(win("GetModuleHandleW"))?;
        for monitor in self.layout.monitors().to_vec() {
            let b = monitor.bounds;
            // SAFETY: the class is registered with this module's instance; the strings are
            // static. The window is destroyed in `destroy_windows`.
            let hwnd = unsafe {
                CreateWindowExW(
                    // No redirection bitmap: the content is a DirectComposition visual.
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                    CLASS,
                    // What Narrator reads: Snipping Tool's name for its overlay pane.
                    w!("Snip capture window"),
                    OVERLAY_STYLE,
                    b.left,
                    b.top,
                    b.right - b.left,
                    b.bottom - b.top,
                    None,
                    None,
                    Some(instance.into()),
                    None,
                )
            }
            .map_err(win("CreateWindowExW"))?;
            // DirectComposition layers: `picture` is an opaque surface (`DXGI_ALPHA_MODE_IGNORE`,
            // painted before the window shows) so DWM occludes any full-screen VRR/MPO game swap
            // chain underneath and runs the display at its full rate; `marks` stays a premultiplied
            // composition swap chain so DWM keeps composing the monitor (an opaque swap chain
            // covering a monitor gets independent flip instead, where the compositor sleeps and
            // on some systems the pointer stops updating).
            let made = self
                .renderer
                .for_layered_window(hwnd.0 as isize, DIM_DARK_CENTER);
            let (picture, marks, stack) = match made {
                Ok(t) => t,
                Err(e) => {
                    // SAFETY: the window was made above and has no state pointer yet.
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return Err(e);
                }
            };
            info!(multiply = stack.multiplies(), "overlay layers");
            let strip = hand_back::make_strip(&stack, b);
            // SAFETY: `ptr` points to the state that owns this window (see `window_proc`).
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr) };
            self.windows.push(Window {
                hwnd,
                monitor,
                picture,
                picture_shown: false,
                picture_part: None,
                picture_paints: 0,
                marks: Layer {
                    target: marks,
                    presented: None,
                    shown_key: None,
                },
                stack,
                image: None,
                backdrop: Backdrop::new(DIM_DARK_CENTER),
                stale: false,
                marks_waiting: false,
                skip_redraw: false,
                fade: None,
                line: line::HighlightLine::new(),
                selection_line: selection_line::SelectionOutline::default(),
                underlay: underlay::OverlayUnderlay::new(),
                hint: hint::OverlayHint::new(),
                veiled: false,
                unveil_tries: 0,
                unveil_waited: Duration::ZERO,
                signal_taken: false,
                latch: None,
                hover_check: None,
                refresh_hz: None,
                took: None,
                presented_at: None,
                underlay_paced_at: None,
                idle_paced_at: None,
                immediate_cooldown_until: None,
                deferred: None,
                signal_seen: None,
                drawing_dirty: Vec::new(),
                vblank: VblankClock::default(),
                signal_qpc: None,
                guard_look: None,
                commit_pending: false,
                placed: Some(b),
                strip,
                strip_shown: false,
            });
        }
        self.built_on = self.renderer.generation();
        // The bars' acrylic: Direct2D prepares its effects on first use, once per blur size,
        // which would delay the first overlay on each monitor scale; and each window's
        // backdrop keeps the bars' shadows it makes. A failure here only loses that head
        // start; painting reports its own errors.
        let dark = snip_win::is_dark_mode();
        let warm_dim = dim_for_theme(dark);
        for w in &self.windows {
            let _ = w.stack.set_dim_theme(dark);
            w.backdrop.set_dim(warm_dim);
            let scale = w.monitor.scale_percent;
            if let Err(e) = warm_up(&self.renderer, scale, dark, &w.backdrop) {
                info!("overlay: acrylic warm-up at {scale} % failed: {e}");
            }
        }
        let mut scales: Vec<u32> = self
            .layout
            .monitors()
            .iter()
            .map(|m| m.scale_percent)
            .collect();
        scales.sort_unstable();
        scales.dedup();
        for scale in scales {
            for text in [START_OVER_HINT, START_OVER_AGAIN_HINT] {
                self.hint_width(text, None, scale);
            }
        }
        Ok(())
    }

    pub(super) fn destroy_windows(&mut self) {
        self.prepared_bar = None;
        self.cancel_foreground_helper(true);
        self.restore_gate.cancel();
        self.cancelled_foreground.clear();
        self.end_slow_pointer();
        for w in self.windows.drain(..) {
            let Window {
                hwnd,
                picture,
                marks,
                stack,
                strip,
                ..
            } = w;
            drop(stack);
            if let Some(strip) = strip {
                // SAFETY: our own window, on its own thread; its composition target goes with
                // the last of this window's layers.
                let _ = unsafe { DestroyWindow(strip) };
            }
            drop(marks);
            drop(picture);
            self.uia.forget(hwnd);
            // Pins' chromes, the toast and the card it holds would go with it.
            owned::release_owned(hwnd, owned::is_lent);
            // SAFETY: our own window, on its own thread; the state pointer is cleared first so
            // no message reaches the state while it is destroyed.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
        self.capture_excluded = false;
        self.system_look = None;
    }

    /// Whether a show over `layout` must make the windows first, cold: another layout,
    /// windows on a device lost since (an editor made the new one), or windows missing
    /// (a renewal that failed half-way). Retired windows ([`Overlay::retired`]) not made
    /// again yet are used as they are: a capture never waits for windows to be made.
    pub(super) fn needs_windows(&self, layout: &Layout) -> bool {
        let (stale, missing) = self.windows_unfit(layout);
        if missing && !stale {
            info!(
                windows = self.windows.len(),
                monitors = self.layout.monitors().len(),
                "overlay: windows missing; made now, cold"
            );
        }
        if self.capture_excluded && !stale && !missing {
            info!(
                "overlay: the retired windows are not made again yet; this capture opens on \
                 them, left out of other programs' screen recordings"
            );
        }
        stale || missing
    }

    /// [`State::needs_windows`]' two reasons, without its log: the windows are stale, or
    /// missing.
    pub(super) fn windows_unfit(&self, layout: &Layout) -> (bool, bool) {
        let stale = layout != &self.layout || self.built_on != self.renderer.generation();
        let missing = self.windows.len() != self.layout.monitors().len();
        (stale, missing)
    }

    pub(super) fn rebuild(&mut self, layout: Layout, ptr: isize) -> Result<(), WinError> {
        self.cancel_by(Cancel::Broken("the windows are made again"));
        self.end_exit(false);
        self.destroy_windows();
        self.layout = layout;
        self.make_windows(ptr)
    }

    /// [`Overlay::warm_up`].
    pub(super) fn warm_up(&mut self) -> f64 {
        let started = Instant::now();
        // Cache the look until a Windows broadcast invalidates it to avoid repeating the
        // WinRT, registry and SPI queries. Release MMCSS and priority boosts immediately.
        let look = SystemLook::query();
        self.system_look = Some(look);
        for w in &mut self.windows {
            late_latch::warm_monitor_hz(&mut w.refresh_hz, || (self.monitor_hz)(w.hwnd));
        }
        hand_back::start();
        drop(snip_win::raise_priority());
        if let Some(p) = self.renderer.gpu_priority() {
            let _ = self.renderer.set_gpu_priority(p);
        }
        snip_capture::ms(started.elapsed())
    }

    /// A tool flyout is about to open (it shows, its opening has not started): what its
    /// frames need is made now, on each window it shows on, so the first frame of its
    /// opening comes without a hitch and the opening's clock starts after it.
    pub(super) fn prepare_flyout(&mut self) {
        let Some(s) = &self.session else { return };
        if s.is_picker() || s.motion.flyout_open() {
            return;
        }
        let Some(f) = s.markup.flyout.as_ref() else {
            return;
        };
        prepare_on(
            s,
            &mut self.windows,
            f.rect,
            None,
            MarkupView {
                flyout: Some(f),
                ..MarkupView::default()
            },
            "flyout",
            prepare_flyout,
        );
    }

    /// Makes ahead, on the bar's monitor, what the menu's and the toolbar's first frames
    /// need ([`prepare_overlay_with`]). Paints nothing.
    pub(super) fn prepare_bars(&mut self) -> Result<(), WinError> {
        let Some(s) = &self.session else {
            return Ok(());
        };
        // Share the per-window refresh-rate cache (`Window::refresh_hz`) with `State::show`
        // and `latch_at`: on ordinary desktop opens, reuse `bar_window`'s already-cached
        // rate with zero extra Win32 queries; over a full-screen game, ensure every output's
        // nominal rate is populated once before the first drag.
        if !self.test_mode {
            let freq = vblank_guard::qpc_freq();
            let monitor_hz = self.monitor_hz;
            if s.full_screen_game.is_some() {
                for w in &mut self.windows {
                    w.ensure_vblank_rate(freq, monitor_hz);
                }
            } else if let Some(w) = self.windows.get_mut(s.bar_window)
                && w.vblank.needs_rate()
                && let Some(hz) = w.refresh_hz
            {
                w.vblank.set_rate(hz, freq);
            }
        }
        let Some(w) = self.windows.get_mut(s.bar_window) else {
            return Ok(());
        };
        let Some(image) = &w.image else {
            return Ok(());
        };
        let picker_by_key = s.picker_by_key();
        let mut view = settled_view(s, w.monitor.bounds, &w.backdrop);
        if picker_by_key {
            view.dim = 0.0;
        }
        // The extractor's: its "no text" card's panel is made too.
        view.markup.extractor = s.is_extractor().then(snip_render::ExtractorView::default);
        let record = s
            .mode
            .record_action(self.video_available, s.selection.mode());
        let origin = w.monitor.bounds;
        let started = Instant::now();
        let mut p = w.marks.target.begin()?;
        p.translate(-origin.left as f32, -origin.top as f32, |p| {
            if picker_by_key {
                prepare_picker_overlay(p, image, &view);
            } else {
                prepare_overlay_with(p, image, &view, record);
            }
        });
        p.finish()?;
        let dark = s.dark;
        let dim = dim_for_theme(dark);
        let scale = s.bar.scale_percent;
        let bar_window = s.bar_window;
        // The line shows Window mode's window and Rectangle mode's zones, never in a mode or
        // a picker without them (it is made on its first use if the mode changes).
        let line_shows = !s.is_picker()
            && match s.selection.mode() {
                Mode::Window => true,
                Mode::Rectangle => self.rectangle_zones != RectangleZones::Off,
                _ => false,
            };
        let selection_line_shows = !s.is_picker() && s.selection.mode() == Mode::Rectangle;
        let selection_line_thin = s.is_extractor();
        let line_look = line::LineLook { scale, dim, dark };
        let nowhere = snip_geometry::RectF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        for (i, other) in self.windows.iter_mut().enumerate() {
            if other.image.is_none() {
                continue;
            }
            if line_shows {
                let _ = other.prepare_line(&self.renderer, line_look);
            }
            if selection_line_shows {
                let _ =
                    other.prepare_selection_line(&self.renderer, line_look, selection_line_thin);
            }
            let _ = other.prepare_hint_layer(&self.renderer);
            if i == bar_window {
                continue;
            }
            // One monitor that cannot draw now leaves the others' warm-up done.
            let warmed = other.marks.target.begin().and_then(|mut p| {
                p.clip(nowhere, |p| {
                    snip_render::prepare_hint(p, scale, dark, &other.backdrop);
                });
                p.finish()
            });
            if let Err(e) = warmed {
                warn!(window = i, "overlay hint shadow not prepared: {e}");
            }
        }
        if picker_by_key
            && self.windows.iter().any(|w| w.marks.presented.is_some())
            && let Some(s) = self.session.as_mut()
            && let (SessionMode::Picker { picker, .. }, Some(frozen)) =
                (&mut s.mode, s.frozen.as_ref())
            && picker.presented(frozen, &self.layout)
        {
            for w in &mut self.windows {
                w.stale = true;
            }
        }
        info!(
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "overlay bars prepared"
        );
        Ok(())
    }

    /// Settle the active capture without disturbing shell handoffs or a pending exit.
    pub(super) fn refresh_motion(&mut self, on: bool) {
        let Some(s) = &mut self.session else { return };
        if s.animations == on {
            return;
        }
        s.animations = on;
        s.motion.set_enabled(on);
        s.flyout_looks.set_enabled(on);
        s.label_shown.set_enabled(on);
        s.lens.set_enabled(on);
        s.marks_motion.set_enabled(on, Instant::now());
        if let SessionMode::Picker { picker, .. } = &mut s.mode {
            picker.set_enabled(on);
        }
        if !on {
            s.picker_leaving = None;
            s.magnetic.pulse_since = None;
            let dim = s.picker_dim.take().map(|fade| fade.to);
            let entering = matches!(s.stage, Stage::Entering { .. });
            if entering {
                self.stop_fade_timer();
                self.settle_entrance(false);
            }
            for w in &mut self.windows {
                if let Some(to) = dim {
                    if w.stack.set_dim(to).is_err() {
                        self.cancel_by(Cancel::Broken("the colour picker's dim failed"));
                        return;
                    }
                    w.commit_pending = true;
                }
                w.forget_marks();
            }
            self.redraw();
        }
    }

    /// Applies a live dark/light theme flip while a session is open: switches the
    /// compositor's Studio Vignette surface, updates each window's acrylic backdrop dim,
    /// and repaints the marks layer in the new theme.
    pub(super) fn refresh_theme(&mut self, dark: bool, contrast: bool) {
        let Some(s) = &mut self.session else { return };
        if s.dark == dark && !contrast {
            return;
        }
        s.dark = dark;
        s.accent = snip_render::contrast::accent_for_theme(dark);
        let base_dim = dim_for_theme(dark);
        for w in &mut self.windows {
            if let Ok(switched) = w.stack.set_dim_theme(dark)
                && switched
            {
                w.commit_pending = true;
            }
            w.backdrop.set_dim(base_dim);
            w.forget_marks();
        }
        self.redraw();
    }

    /// Warms up the overlay bars and magnetic window rectangles: directly in tests, or via
    /// a posted message in live sessions so Frame 1 and immediate pointer input are never
    /// blocked by backdrop preparation.
    pub(super) fn schedule_prepare_bars(&mut self) {
        if self.test_mode {
            if let Err(e) = self.prepare_bars() {
                info!("overlay: preparing the bars failed: {e}");
            }
            self.ensure_magnetic_rects();
            self.begin_zones();
        } else if let Some(first) = self.windows.first() {
            post_overlay(first.hwnd.0 as isize, WM_OVERLAY_PREPARE_BARS, 0);
        }
    }
}
