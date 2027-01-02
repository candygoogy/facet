//! Starting a capture, up to confirm.

use super::*;

/// Process-local correlation token for capture and delivery counters.
pub(crate) fn run_token() -> u64 {
    static RUN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *RUN.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64
    })
}

/// How a capture starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Start {
    /// The overlay opens, in this mode or else the remembered one.
    Overlay(Option<ModeName>),
    /// PrtScn or Alt+PrtScn, with no overlay.
    Instant(InstantRequest),
    /// The Text extractor's overlay: a rectangle whose text is recognised,
    /// [`Trigger::TextExtractor`]. Never an instant capture: the picture is not delivered.
    TextExtractor,
    /// The overlay opened straight in the colour picker, [`Trigger::ColorPicker`]. Never an
    /// instant capture: the picture is not delivered.
    ColorPicker,
    /// The overlay opens on its Record side, in this mode or else the
    /// remembered one; never an instant capture.
    Record(Option<Mode>),
}

/// How an overlay opens with `check` read:
/// - Over a full-screen program whose pointer is free (a game menu showing the normal
///   pointer, a browser in F11): without taking focus, so the program is not minimised.
/// - Over a full-screen game that locks the pointer (hidden or clipped into a tight box,
///   e.g. War Thunder or Roblox first-person): focused, so Windows restores Facet's crosshair
///   cursor and releases the game's cursor lock on the already-frozen frame.
/// - Otherwise: the usual focused overlay.
pub(super) fn overlay_activation(check: &FullScreenCheck) -> Activation {
    if check.is_full_screen_app() && !check.pointer_locked() {
        Activation::Unfocused
    } else {
        Activation::Focused
    }
}

/// The window the overlay keeps zones off for its session ([`Overlay::set_zone_game`]): the
/// exact foreground window `check` read, when the overlay opens without the focus
/// (`activation`) over a full-screen game. A browser in F11 or another full-screen app that
/// is no game keeps its zones.
pub(super) fn zone_game_window(
    check: Option<&FullScreenCheck>,
    activation: Activation,
) -> Option<u64> {
    check
        .filter(|c| activation == Activation::Unfocused && c.is_full_screen_game())
        .and_then(|c| c.foreground)
}

/// Trimming has to wait for prepared capture textures too. The prefix's own
/// paint cooldown still depends only on drawing.
pub(super) fn graphics_in_use<T>(drawing: bool, prefix: &Warm<Option<T>>) -> bool {
    drawing || prefix.has_sessions()
}

/// Prepare the same bar we will show. The last session may have reported no choices
/// (for example a colour pick), or Settings may have changed since that session.
pub(super) fn capture_choices(
    start: Start,
    remembered: Option<(Mode, bool)>,
    saved: &Screenshots,
) -> (Mode, bool) {
    let (mode, quick_markup) =
        remembered.unwrap_or((mode_from_name(saved.mode), saved.quick_markup));
    let mode = match start {
        Start::Overlay(Some(named)) => mode_from_name(named),
        Start::Record(Some(named)) => named,
        _ => mode,
    };
    (mode, quick_markup)
}

/// Whether freezing the screen may schedule a deferred live-screen WGC capture to scrub a
/// software pointer: disabled over full-screen games so Desktop Duplication's immediate
/// frame is kept final (never overwritten after focus changes, never toggling
/// `WDA_EXCLUDEFROMCAPTURE`, and never stalling `settle()`).
fn should_defer_clean(check: Option<&FullScreenCheck>) -> bool {
    !check.is_some_and(FullScreenCheck::is_full_screen_app)
}

/// Whether the capture `start` opens asks the zones' worker for the top-level windows at
/// the key press ([`Overlay::zone_windows_ahead`]): the overlay opens (Snip or Record side)
/// in a mode that brings no window list of its own. `remembered` is the
/// mode of the last capture of this run, `saved` the settings' one. Window mode lists
/// the windows itself before it shows; the tools opened by their own key show no zones.
fn lists_windows_ahead(
    start: Start,
    remembered: Option<Mode>,
    saved: Mode,
    zones: RectangleZones,
) -> bool {
    let mode = match start {
        Start::Overlay(mode) => mode.map(mode_from_name),
        Start::Record(mode) => mode,
        _ => return false,
    };
    zones != RectangleZones::Off && mode.or(remembered).unwrap_or(saved) != Mode::Window
}

/// Whether the overlay opened over a full-screen game (and its monitor rect if known),
/// independent of `[recording] game_mode`, so foreground helper safety and per-output VRR
/// pacing never depend on a recording preference.
fn overlay_full_screen_game(check: Option<&FullScreenCheck>) -> Option<Option<Rect>> {
    check.filter(|c| c.is_full_screen_game()).map(|c| c.monitor)
}

/// Whether recordings started from the overlay over a full-screen game should use quiet
/// game mode (`RecordJob::quiet_game = true`), gated by `[recording] game_mode`.
fn overlay_quiet_game_recording(
    check: Option<&FullScreenCheck>,
    game_mode: bool,
) -> Option<Option<Rect>> {
    if game_mode {
        overlay_full_screen_game(check)
    } else {
        None
    }
}

/// The verified game HWND and its monitor to start recording immediately (skipping the
/// freeze, overlay and countdown) when `Start::Record(_)` fires while a full-screen game is
/// in front and `[recording] game_mode` is on. The verdict and verified HWND travel together
/// so the commit site can positively verify the game still owns foreground at commit time.
pub(super) fn instant_game_record_target(
    start: Start,
    check: Option<&FullScreenCheck>,
    recording_active: bool,
    recording_offered: bool,
    game_mode: bool,
) -> Option<(isize, Rect)> {
    if !matches!(start, Start::Record(_)) || recording_active || !recording_offered || !game_mode {
        return None;
    }
    let check = check?;
    let game_hwnd = check.verified_full_screen_game()?;
    let monitor = check.monitor?;
    Some((game_hwnd, monitor))
}

/// The mode an `ms-screenclip:` link that names a mode or a delay opens the overlay in: the
/// one it names, else the remembered one, else the saved one, but never Full screen, which
/// takes the picture with no selection. Windows' own keys send neither, so only links that
/// any page or program can open come here, and they always wait for the user, as Snipping
/// Tool's do.
pub(super) fn link_mode(
    named: Option<ModeName>,
    remembered: Option<ModeName>,
    saved: ModeName,
) -> ModeName {
    match named.or(remembered).unwrap_or(saved) {
        ModeName::FullScreen => ModeName::Rectangle,
        mode => mode,
    }
}

/// One request through both freeze attempts, even if the window moves.
/// None takes the whole screen. Some(0) queries the foreground window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct InstantRequest {
    pub(super) window: Option<isize>,
    pub(super) ticket: snip_output::ClipTicket,
}

impl InstantRequest {
    pub(super) fn new(window: Option<isize>, sequence: u32) -> Self {
        Self {
            window,
            ticket: snip_output::ClipTicket::at_sequence(sequence),
        }
    }

    pub(super) fn kind(self) -> InstantKind {
        if self.window.is_some() {
            InstantKind::Window
        } else {
            InstantKind::FullScreen
        }
    }

    fn trigger(self) -> Trigger {
        if self.window.is_some() {
            Trigger::WindowNow
        } else {
            Trigger::FullScreenNow
        }
    }
}

/// Which kind of instant (no-overlay) capture is being delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InstantKind {
    /// Plain PrtScn with `print_screen_full_screen` on.
    FullScreen,
    /// Alt+PrtScn with `take_window_key` on.
    Window,
}

/// Only a session that can deliver a screenshot needs a copy of the pointer.
/// Classic Record can switch to Snip, but instant recording cannot.
pub(super) fn screenshot_pointer(start: Start, screenshots: &Screenshots) -> bool {
    screenshots.pointer
        && match start {
            Start::Overlay(_) | Start::Instant(_) => true,
            Start::Record(_) => !screenshots.unified_overlay,
            Start::TextExtractor | Start::ColorPicker => false,
        }
}

/// The region a capture of `start` takes at once, with no overlay; `None` when the overlay
/// opens (or when a window capture's frame lies wholly outside every monitor).
/// Plain PrtScn with `print_screen_full_screen` on takes the whole virtual screen of
/// `layout` (gaps between monitors come out transparent); Alt+PrtScn with `take_window_key`
/// on takes `window_frame` cut to the monitors of `layout`.
pub(super) fn instant_region(
    start: Start,
    layout: &Layout,
    window_frame: Option<Rect>,
) -> Option<Rect> {
    let Start::Instant(request) = start else {
        return None;
    };
    match request.window {
        None => Some(layout.virtual_bounds()),
        Some(_) => {
            window_frame.and_then(|frame| crate::window_copy::clip_window_to_screens(frame, layout))
        }
    }
}

/// Finish only the pixels needed for this screenshot before logging its capture method.
fn settle_instant(frozen: &mut Frozen, region: Rect) {
    let waited = Instant::now();
    if !frozen.settle_for_output(region).is_empty() {
        info!(
            clean_wait_ms = ms_since(waited),
            "capture: waited for the pointer-free picture"
        );
    }
}

/// Samples the active window around a freeze, including any deferred pointer-free frame.
pub(super) fn freeze_window<T>(
    hwnd: isize,
    mut frame: impl FnMut(isize) -> Option<Rect>,
    mut freeze: impl FnMut(Rect) -> Result<T, CaptureError>,
) -> Result<Option<T>, CaptureError> {
    let Some(mut before) = frame(hwnd) else {
        return Ok(None);
    };
    // A move or DPI change can put unrelated pixels under the old frame. Try once
    // more with a fresh picture of the same window. Never follow it indefinitely.
    for _ in 0..2 {
        let pixels = freeze(before)?;
        let Some(after) = frame(hwnd) else {
            return Ok(None);
        };
        if after == before {
            return Ok(Some(pixels));
        }
        before = after;
    }
    Ok(None)
}

impl App {
    fn ignored_trigger(&mut self, action: Trigger, reason: &'static str) {
        let now = Instant::now();
        if self
            .last_ignored_trigger
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1))
        {
            self.last_ignored_trigger = Some(now);
            info!(?action, reason, "trigger ignored");
        }
    }

    /// Starts a capture for `t`. Ignored while the overlay is open, while a delayed capture
    /// waits, and while Core is paused. `Trigger::Record` is ignored with recording off
    /// (`recording.enabled`), unless it stops the recording under way.
    pub fn on_trigger(&mut self, t: Trigger) {
        self.on_trigger_from(t, None);
    }

    /// [`App::on_trigger`], for a trigger the keyboard hook's callback saw at `hooked`.
    pub(super) fn on_trigger_from(&mut self, t: Trigger, hooked: Option<Instant>) {
        let now = Instant::now();
        self.trigger_at = Some(now);
        self.hook_ms = hooked.map(|h| snip_capture::ms(now.saturating_duration_since(h)));
        match t {
            // During a recording the key stops it (the helper turns a stop during the
            // countdown into a discard).
            Trigger::Record if !self.paused && self.recorder.active() => {
                self.drop_warm(DropReason::Unused);
                info!("record key: stop");
                self.recorder.send(snip_ipc::VideoRequest::Stop);
            }
            Trigger::Record if self.paused || !self.settings.recording.enabled => {
                self.ignored_trigger(t, if self.paused { "paused" } else { "disabled" });
                self.drop_warm(DropReason::Unused);
            }
            Trigger::Record => self.capture(Start::Record(None)),
            Trigger::Screenshot
            | Trigger::FullScreenNow
            | Trigger::WindowNow
            | Trigger::TextExtractor
            | Trigger::ColorPicker
                if self.paused =>
            {
                self.ignored_trigger(t, "paused");
                self.drop_warm(DropReason::Unused);
            }
            // Not bound then; a hook installed before the settings changed may still fire.
            Trigger::TextExtractor if !self.settings.text.enabled => {
                self.ignored_trigger(t, "disabled");
                self.drop_warm(DropReason::Unused);
            }
            Trigger::Screenshot => self.capture(Start::Overlay(None)),
            Trigger::FullScreenNow | Trigger::WindowNow => {
                let window = (t == Trigger::WindowNow).then_some(0);
                if window.is_some() {
                    self.window_copy.disarm();
                }
                self.capture(Start::Instant(InstantRequest::new(
                    window,
                    snip_output::clipboard_number(),
                )));
            }
            Trigger::TextExtractor => self.capture(Start::TextExtractor),
            Trigger::ColorPicker => self.capture(Start::ColorPicker),
            // No capture: the sessions made ahead are not needed. Not while paused or
            // while a capture is under way.
            Trigger::PinClipboard => {
                self.drop_warm(DropReason::Unused);
                if !self.paused && !self.busy() {
                    self.pin_clipboard();
                }
            }
        }
    }

    pub(crate) fn request_screenshot(&mut self, mode: Option<ModeName>, delay: Option<u8>) {
        match delay {
            Some(seconds) if !self.busy() => {
                self.delay_pending.store(true, Ordering::Release);
                if let Some(routing) = &self.keys.routing {
                    routing.refresh_window_key();
                }
                self.delay_id += 1;
                let id = self.delay_id;
                let mb = self.mailbox.clone();
                let (cancel, cancelled) = mpsc::channel::<()>();
                self.delay_cancel = Some(cancel);
                let spawned =
                    std::thread::Builder::new()
                        .name("snip-delay".into())
                        .spawn(move || {
                            let wait = Duration::from_secs(u64::from(seconds));
                            if cancelled.recv_timeout(wait) == Err(RecvTimeoutError::Timeout) {
                                mb.send(Event::DelayOver(mode, id));
                            }
                        });
                if spawned.is_err() {
                    self.cancel_delay();
                    warn!("delay: cannot start the timer");
                }
            }
            Some(_) => {}
            None => {
                self.trigger_at = Some(Instant::now());
                self.hook_ms = None;
                self.capture(Start::Overlay(mode));
            }
        }
    }

    pub(super) fn capture(&mut self, start: Start) {
        // Any trigger uses the sessions made ahead, if there are any: they were made for
        // Win+Shift+S, but PrtScn or a command line may come while they exist. A capture
        // that stops early drops them.
        if let Some(warm) = self.warm.take() {
            self.kill_timer(WARM_TIMER);
            self.capture_now(start, warm);
            self.release_prefix();
        } else {
            self.capture_now(start, None);
        }
    }

    fn capture_now(&mut self, start: Start, warm: Option<WarmDuplication>) {
        self.watch_work(Work::CAPTURE);
        let warm_check = self.warm_fs_check.take();
        if self.busy() {
            let action = match start {
                Start::Overlay(_) => Trigger::Screenshot,
                Start::Instant(request) => request.trigger(),
                Start::Record(_) => Trigger::Record,
                Start::TextExtractor => Trigger::TextExtractor,
                Start::ColorPicker => Trigger::ColorPicker,
            };
            self.ignored_trigger(
                action,
                if self.delay_pending() {
                    "delayed"
                } else {
                    "busy"
                },
            );
            return;
        }
        self.captures_started += 1;
        let capture_id = self.captures_started;
        let _capture_span = info_span!("capture", id = capture_id).entered();
        if self.overlay.is_none() {
            info!("capture: no windows in this run");
            return;
        }
        // A recent prefix check on the same window saves another desktop
        // and full-screen query. Its age includes making the warm sessions.
        let reused_check = warm.as_ref().and(warm_check).and_then(|check| {
            check.reuse(Instant::now(), || {
                // SAFETY: plain Win32 query returning the current foreground HWND.
                unsafe { GetForegroundWindow() }.0 as isize
            })
        });
        if reused_check.is_none() && !snip_win::desktop_is_interactive() {
            info!("capture: the desktop is not the user's (lock screen?); nothing happens");
            return;
        }
        // The last overlay may still be fading out: it goes first, so neither the game check
        // nor the freeze sees it.
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.end_exit();
        }
        // Read before the freeze, while the game is still the foreground window. Plain
        // PrtScn opens no overlay, so it needs no look.
        let check = if matches!(
            start,
            Start::Overlay(_) | Start::TextExtractor | Start::ColorPicker | Start::Record(_)
        ) {
            Some(reused_check.unwrap_or_else(self.full_screen_check))
        } else {
            None
        };
        // The toast would sit over the capture bar, which takes the same place: it leaves
        // over the overlay as that shows (below). Plain PrtScn opens no overlay
        // ([`instant_region`]): the toast stays, left out of the capture, and the new one
        // takes its place ([`App::show_toast`]). An open tray menu goes at once.
        self.tray_menu = None;
        self.pin_menu = None;
        self.waiting.toast = None;
        if let Some((game_hwnd, monitor)) = instant_game_record_target(
            start,
            check.as_ref(),
            self.recorder.active(),
            self.settings.recording.enabled,
            self.settings.recording.game_mode,
        ) {
            let monitors = snip_win::monitors()
                .map(|l| l.monitors().iter().map(|m| m.bounds).collect::<Vec<_>>())
                .ok()
                .filter(|ms| ms.contains(&monitor))
                .unwrap_or_else(|| vec![monitor]);
            // Start quiet recording only if the game still owns the foreground.
            // A missing foreground window, another app or Facet itself cancels it.
            let live_fg = self.overlay.as_ref().map_or(0, Overlay::current_foreground);
            let game_is_ours = self
                .overlay
                .as_ref()
                .is_some_and(|o| o.owns_app_window(game_hwnd));
            if live_fg != game_hwnd || game_is_ours {
                info!(
                    foreground_changed = live_fg != game_hwnd,
                    game_is_ours,
                    "capture: game no longer owns foreground at quiet-recording commit; cancelling"
                );
                return;
            }
            self.waiting.interrupt_warning();
            self.toast = None;
            info!("capture: full-screen game in front; starting quiet recording at once");
            let options = RecordOptions {
                from_start_bar: false,
                bar_reveal_delay_ms: 0,
                countdown_override: Some(false),
                quiet_game: true,
            };
            if let Err(why) = self.start_recording_with(
                RecordSelection::Zone {
                    zone: monitor,
                    monitors,
                },
                options,
            ) {
                info!(?why, "record: instant game recording not started");
            }
            return;
        }
        // The windows as they are now, for Rectangle mode's zones: the zones' worker lists
        // them during the freeze (one send here). A menu, a flyout or a tooltip is in the
        // frozen picture but closes as the overlay takes the foreground, and a list made
        // after the first frame has lost it. Not for an instant game recording (above),
        // which opens no overlay.
        if lists_windows_ahead(
            start,
            self.remembered.map(|(mode, _)| mode),
            mode_from_name(self.settings.screenshots.mode),
            self.settings.screenshots.rectangle_zones,
        ) && let Some(overlay) = &self.overlay
        {
            overlay.zone_windows_ahead();
        }
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        let freeze_started = Instant::now();
        let warm_sessions = warm.as_ref().map_or(0, WarmDuplication::len);
        let freeze_options = FreezeOptions {
            defer_clean: should_defer_clean(check.as_ref()),
            pointer: screenshot_pointer(start, &self.settings.screenshots),
        };
        // Once the overlay, toast and menus close, paint while new duplication sessions wait
        // for the compositor's first frame (about 5.5 ms). Over a game, wait for the
        // final key, when duplication would open anyway. On 2026-12-11 this cut median
        // shown_ms from 8.28/8.73 ms to 7.39/7.79 ms after 20 s idle.
        let overlap =
            warm.is_none() && check.is_some() && self.prefix_warm.on_prefix(Instant::now());
        let (mode, quick_markup) =
            capture_choices(start, self.remembered, &self.settings.screenshots);
        let mut cold_warm_ms = None;
        let warm = if overlap {
            let made = snip_win::monitors()
                .ok()
                .zip(overlay.device().ok())
                .map(|(layout, device)| WarmDuplication::make(&device, &layout))
                .filter(|w| !w.is_empty());
            if made.is_some() {
                cold_warm_ms = overlay
                    .prefix_warm(mode, quick_markup)
                    .map_err(|why| debug!(why, "warm-up: first frame not painted at the freeze"))
                    .ok();
            }
            made
        } else {
            warm
        };
        let cold_sessions = if overlap {
            warm.as_ref().map_or(0, WarmDuplication::len)
        } else {
            0
        };
        // The last fade has ended above. Even a capture without a keyboard
        // prefix can use the previous frame's storage now, never its pixels.
        let warm = match self.spare_pictures.take() {
            Some(spare) => Some(spare.attach(warm)),
            None => warm,
        };
        let (mut frozen, window_frame) = if let Start::Instant(InstantRequest {
            window: Some(hwnd),
            ..
        }) = start
        {
            let mut warm = warm;
            let result = freeze_window(hwnd, self.active_window_frame, |frame| {
                let mut frozen =
                    freeze_now(overlay, &mut self.freeze, warm.take(), freeze_options)?;
                if let Some(region) = instant_region(start, frozen.layout(), Some(frame)) {
                    settle_instant(&mut frozen, region);
                }
                Ok((frozen, Some(frame)))
            });
            match result {
                Ok(Some(pair)) => pair,
                failure => {
                    warn!(error = ?failure.err(), "capture: active window lost or unstable");
                    let area = primary_work_area().map(|(r, _)| r).unwrap_or_default();
                    self.show_toast(
                        area,
                        ToastSays::Say(
                            snip_render::ToastKind::Problem,
                            crate::window_copy::WINDOW_CAPTURE_FAILED,
                        ),
                    );
                    return;
                }
            }
        } else {
            match freeze_now(overlay, &mut self.freeze, warm, freeze_options) {
                Ok(f) => (f, None),
                Err(e) => {
                    error!("capture: cannot freeze the screen: {e}");
                    overlay.drop_zone_windows_ahead();
                    return;
                }
            }
        };
        // A session over a full-screen game is bound to the checked game HWND across the
        // freeze: if the user switched to a confirmed foreign application during the freeze,
        // cancel cleanly before touching pins/toasts or showing the overlay. On ordinary
        // desktop opens (`is_full_screen_app() == false`), this branch does zero extra work.
        if let Some(game_hwnd) = check
            .as_ref()
            .and_then(FullScreenCheck::verified_full_screen_app)
        {
            let after_fg = overlay.current_foreground();
            if after_fg != 0 && after_fg != game_hwnd && !overlay.owns_app_window(after_fg) {
                info!(
                    "capture: foreground switched to a foreign app during freeze; cancelling before show"
                );
                overlay.drop_zone_windows_ahead();
                return;
            }
        }
        let frozen_ms = self.trigger_at.map(|t| t.elapsed().as_secs_f64() * 1000.0);
        // Before the trigger reached the UI thread: from the hook's callback (none for a
        // hotkey or a command line).
        let hook_ms = self.hook_ms;
        // The freeze itself, and what came before it since the trigger (the checks).
        let freeze_ms = ms_since(freeze_started);
        let before_freeze_ms = self
            .trigger_at
            .map(|t| snip_capture::ms(freeze_started.saturating_duration_since(t)));
        let activation = check
            .as_ref()
            .map_or(Activation::Focused, overlay_activation);
        // What the game check read, for the log lines below.
        let (quns, covers_monitor, pointer_hidden, pointer_clipped, non_game_app) = match check {
            Some(c) => (
                c.state.to_string(),
                c.covers_monitor,
                c.pointer_hidden,
                c.pointer_clipped,
                c.non_game_app,
            ),
            None => (String::new(), false, false, false, false),
        };
        if let Start::Instant(request) = start
            && let Some(region) = instant_region(start, frozen.layout(), window_frame)
        {
            match request.window {
                Some(_) => info!(
                    hook_ms,
                    frozen_ms,
                    before_freeze_ms,
                    freeze_ms,
                    warm_sessions,
                    "capture: Alt+PrtScn; the active window at once"
                ),
                None => info!(
                    hook_ms,
                    frozen_ms,
                    before_freeze_ms,
                    freeze_ms,
                    warm_sessions,
                    "capture: PrtScn; the whole screen at once"
                ),
            }
            // A window settled before its frame was checked again.
            if window_frame.is_none() {
                settle_instant(&mut frozen, region);
            }
            log_freeze_notes(&frozen);
            self.instant_delivery = Some(request);
            self.deliver(
                Region::Rect(region),
                None,
                CaptureOutput::Image,
                CaptureSource {
                    parts: None,
                    frozen,
                    read: None,
                    attempt: Some(capture_id),
                },
                true,
                false,
            );
            return;
        } else if matches!(start, Start::Instant(_)) {
            warn!("capture: active window lies outside all screens");
            self.show_toast(
                frozen.layout().virtual_bounds(),
                ToastSays::Say(
                    snip_render::ToastKind::Problem,
                    crate::window_copy::WINDOW_CAPTURE_FAILED,
                ),
            );
            return;
        }
        // Shown with Desktop Duplication's picture while the pointer-free one is fetched.
        let clean_pending = frozen.clean_pending();
        // Logged once the overlay shows, not before.
        let notes = frozen.notes();
        let s = &self.settings.screenshots;
        let t = &self.settings.text;
        overlay.set_picker_options(s.picker_copy_on_click, s.picker_copy_format);
        overlay.set_selection_magnifier(s.selection_magnifier);
        overlay.set_unified_overlay(s.unified_overlay);
        overlay.set_magnifier_slow_pointer(s.magnifier_slow_pointer);
        overlay.set_magnifier_hint_shown(s.magnifier_hint_shown);
        overlay.set_magnetic_edges(s.magnetic_edges);
        overlay.set_rectangle_zones(s.rectangle_zones);
        overlay.set_zones_light(s.zones_light);
        overlay.set_pins(s.pins);
        overlay.set_zones_hint_shown(s.zones_hint_shown);
        overlay.set_text(t.enabled, self.mailbox.text_sink());
        overlay.set_pen_hides(t.pen_hides_words);
        let options = ExtractorOptions {
            auto_copy: t.extractor_auto_copy,
            remove_line_breaks: t.extractor_remove_line_breaks,
        };
        overlay.set_extractor_options(options);
        // Paused, none of them opens anything.
        overlay.set_tool_keys(if self.paused {
            ToolKeys::default()
        } else {
            let keys = self.settings.shortcuts.menu_keys();
            ToolKeys {
                text_extractor: keys.text,
                color_picker: keys.color_picker,
            }
        });
        overlay.set_tool_memory(&self.tools);
        overlay.set_full_screen_app(overlay_quiet_game_recording(
            check.as_ref(),
            self.settings.recording.game_mode,
        ));
        overlay.set_full_screen_game(overlay_full_screen_game(check.as_ref()));
        overlay.set_full_screen_open_check(check.as_ref().map(|c| {
            if let Some(hwnd) = c.verified_full_screen_app() {
                (hwnd, true)
            } else {
                (c.verified_foreground().unwrap_or(0), false)
            }
        }));
        overlay.set_zone_game(zone_game_window(check.as_ref(), activation));
        offer_video(overlay, &self.settings, start);
        // Windows the show would make again (a new monitor layout or device) are made now, so
        // the pins, the toast and the card are lent to the windows that show.
        let lends = self.pins.count() > 0
            || self.toast.is_some()
            || self.preview.as_ref().is_some_and(Preview::is_open);
        if lends && let Err(e) = overlay.ready_windows(frozen.layout()) {
            warn!("capture: the overlay's windows are not made ahead: {e}");
        }
        // The frozen picture leaves the pins' chromes out: lent to the overlay's windows, they
        // stay above them as they show, then fade out instead of vanishing.
        if self.pins.count() > 0 {
            self.pins.cover(&overlay.windows_for(frozen.layout()));
        }
        // So are the toast and the corner card: lent the same way, they leave there (the
        // toast over 83 ms as the capture bar takes its place, the card over 167 ms), the
        // card for good, so a cancelled capture does not bring it back.
        if self.toast.is_some() || self.preview.as_ref().is_some_and(Preview::is_open) {
            let started = Instant::now();
            let owners = overlay.windows_for(frozen.layout());
            self.waiting.interrupt_warning();
            let toast = self.toast.as_mut().map(|t| t.cover(&owners)).is_some();
            // cover ends the window like a close click, but the user did not
            // dismiss a failed save. Invalidate this turn before its callback.
            self.waiting.recovery.interrupt();
            let card = self.preview.as_ref().map(|p| p.cover(&owners)).is_some();
            info!(
                toast,
                card,
                lent = !owners.is_empty(),
                cover_us = started.elapsed().as_micros() as u64,
                "capture: the toast and the card leave over the overlay"
            );
        }
        let trigger = self.trigger_at.unwrap_or_else(Instant::now);
        let window_progress = (mode == Mode::Window
            && !matches!(start, Start::TextExtractor | Start::ColorPicker))
        .then(WindowProgress::default);
        overlay.zone_attempt(capture_id, trigger, window_progress.clone());
        let shown = if start == Start::TextExtractor {
            overlay.show_extractor_checked(frozen, options, activation)
        } else if start == Start::ColorPicker {
            overlay.show_picker_checked(frozen, activation)
        } else if let Some(progress) = window_progress {
            // Frameless popups show with their own bounds; what they show is looked at off
            // the open's path, and narrows them when it comes.
            let (windows, hug) = progress.list();
            let shown = overlay.show_with_checked(frozen, windows, mode, quick_markup, activation);
            if shown.is_ok()
                && let Some(hug) = hug
            {
                overlay.hug_later(hug);
            }
            shown
        } else {
            overlay.show_with_lazy_windows(frozen, mode, quick_markup, activation)
        };
        if self.pins.is_covered() && !(shown.is_ok() && overlay.is_open()) {
            self.pins.uncover();
        }
        if let Err(e) = shown {
            error!("capture: cannot show the overlay: {e}");
            overlay.drop_zone_windows_ahead();
            return;
        }
        let deferred = overlay.note_deferred(self.trigger_at);
        self.sync_key_routing();
        if let (Some(t), Some(frozen_ms)) = (self.trigger_at, frozen_ms) {
            info!(
                hook_ms,
                frozen_ms,
                shown_ms = t.elapsed().as_secs_f64() * 1000.0,
                before_freeze_ms,
                freeze_ms,
                warm_sessions,
                cold_sessions,
                cold_warm_ms,
                quns = quns.as_str(),
                covers_monitor,
                pointer_hidden,
                pointer_clipped,
                non_game_app,
                ?activation,
                clean_pending,
                text_extractor = start == Start::TextExtractor,
                color_picker = start == Start::ColorPicker,
                deferred,
                "capture: overlay {}",
                if deferred { "prepared" } else { "shown" }
            );
        }
        for (index, note) in notes.iter().enumerate() {
            log_freeze_timing(index, note.timing);
        }
        // After the open and its log: the chromes the overlay holds fade out over it.
        if self.pins.is_covered() {
            self.pins.fade_covered();
        }
        // And Facet's notification banners still on screen leave it: Windows shows them
        // above the overlay, where they would cover what is to be picked. Only now, once
        // the picture is frozen: a banner up at the hotkey is in it, under the overlay like
        // the rest of the screen, and can be captured. After the first frame, so the call to
        // Windows on the notifier's thread never competes with the open.
        if let Some(notifier) = self.notifier.as_mut() {
            notifier.hide_banners("overlay");
        }
    }

    pub(super) fn finish_capture(&mut self, result: OverlayResult, source: CaptureSource) {
        let choices = self.overlay.as_ref().and_then(Overlay::last_choices);
        let choices = choices.map(|(mode, quick)| (crate::command::name_from_mode(mode), quick));
        let copy_on_click = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_copy_on_click_change);
        let extractor = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_extractor_change);
        let record_sound = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_record_sound_change);
        let magnifier_hint = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_magnifier_hint_change);
        let zones_hint = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_zones_hint_change);
        let skip_hidden_scan = self
            .overlay
            .as_ref()
            .is_some_and(Overlay::hidden_scan_was_clear);

        // A copy hands the foreground back when the clipboard answers.
        let delivered_now = !matches!(
            result,
            OverlayResult::Copy(..)
                | OverlayResult::ColorCopied { .. }
                | OverlayResult::TextCopied { .. }
        );
        match result {
            OverlayResult::Cancelled => self.keep_pictures(source.frozen.into_pictures()),
            OverlayResult::Record(selection) => {
                // Before the recording's job is made from the settings.
                if let Some(sound) = record_sound {
                    self.remember_record_sound(sound);
                }
                let (from_start_bar, bar_reveal_delay_ms, quiet_game, countdown_override) =
                    self.overlay.as_mut().map_or((true, 0, false, None), |o| {
                        (
                            o.take_record_from_start_bar(),
                            o.take_record_bar_reveal_delay_ms(),
                            o.take_record_quiet_game(),
                            o.take_record_countdown_override(),
                        )
                    });
                let options = RecordOptions {
                    from_start_bar,
                    bar_reveal_delay_ms,
                    countdown_override,
                    quiet_game,
                };
                if let Err(why) = self.start_recording_with(selection, options) {
                    if let Some(o) = &mut self.overlay {
                        o.cancel_record_hold();
                    }
                    info!(?why, "record: not started");
                }
                self.persist_overlay_choices(
                    choices,
                    copy_on_click,
                    extractor,
                    None,
                    magnifier_hint,
                    zones_hint,
                );
                return;
            }
            OverlayResult::Copy(region, drawing) => {
                let closed = self.overlay.as_mut().is_some_and(Overlay::take_closed_copy);
                if closed {
                    // An earlier capture's own end is not this one's.
                    self.poll_reading(true);
                    let area = region.bounds();
                    self.closed
                        .push(ClosedCapture::new(self.next_capture, area));
                }
                self.deliver(
                    region,
                    drawing,
                    CaptureOutput::Image,
                    source,
                    true,
                    skip_hidden_scan,
                );
                // The GPU may still be busy or have failed. Never wait for it to start fading.
                if let Some(o) = &mut self.overlay {
                    o.finish_copy_exit();
                }
            }
            OverlayResult::CopyPngFile(region, drawing) => {
                self.deliver(
                    region,
                    drawing,
                    CaptureOutput::PngFile,
                    source,
                    true,
                    skip_hidden_scan,
                );
            }
            OverlayResult::SaveAs(region, drawing) => {
                self.deliver(
                    region,
                    drawing,
                    CaptureOutput::SaveAs,
                    source,
                    true,
                    skip_hidden_scan,
                );
            }
            OverlayResult::Pin(region, drawing) => {
                self.pin_capture(region, drawing, source, skip_hidden_scan);
            }
            OverlayResult::ColorCopied { colour, at } => {
                self.copy_value(colour.value(), at, ToastSays::ColourCopied(colour));
                self.keep_pictures(source.frozen.into_pictures());
            }
            OverlayResult::TextCopied { text, at } => {
                self.copy_value(text, at, ToastSays::TextCopied);
                self.keep_pictures(source.frozen.into_pictures());
            }
        }
        // A result without a clipboard reply (for example a pin) is delivered now.
        if delivered_now && let Some(o) = &mut self.overlay {
            o.hand_back_now();
        }
        // The choices go to the settings file's writer thread, never in the way of the read
        // back.
        self.persist_overlay_choices(
            choices,
            copy_on_click,
            extractor,
            record_sound,
            magnifier_hint,
            zones_hint,
        );
    }

    /// A colour's value or the extractor's text goes to the clipboard. The
    /// answer wakes Core as for a picture. No sound, card, save or text in logs.
    fn copy_value(&self, text: String, at: Rect, says: ToastSays) {
        let notice = TextNotice {
            capture: self.captures_started,
            at,
            success: self.settings.screenshots.copied_toast.then_some(says),
        };
        let mb = self.mailbox.clone();
        snip_output::clipboard::copy_text_then(text, move |result| {
            match (says, result) {
                (ToastSays::ColourCopied(_), Ok(())) => {
                    info!("colour picker: the value is on the clipboard")
                }
                (ToastSays::ColourCopied(_), Err(e)) => {
                    warn!("colour picker: cannot copy the value: {e}")
                }
                (_, Ok(())) => info!("text extractor: the text is on the clipboard"),
                (_, Err(e)) => warn!("text extractor: cannot copy the text: {e}"),
            }
            mb.send(Event::Call(Box::new(move |app: &mut App| {
                if notice.finish(app.captures_started, result.is_ok(), &mut app.waiting)
                    && let Some(o) = &mut app.overlay
                {
                    o.hand_back_now();
                }
            })));
        });
    }

    /// The hook saw the instant capture at `seen`. Only a window capture
    /// disarms the watch for Windows' own Alt+PrtScn.
    pub(super) fn on_instant_capture(&mut self, request: InstantRequest, seen: Instant) {
        let now = Instant::now();
        self.trigger_at = Some(now);
        self.hook_ms = Some(snip_capture::ms(now.saturating_duration_since(seen)));
        if self.paused {
            self.ignored_trigger(request.trigger(), "paused");
            self.drop_warm(DropReason::Unused);
            return;
        }
        if request.window.is_some() {
            self.window_copy.disarm();
        }
        self.capture(Start::Instant(request));
    }
}

/// Logs how each monitor of an instant capture (no overlay) was frozen, as the overlay's
/// `overlay freeze` lines do: the method, what Desktop Duplication said about the pointer,
/// and whether its picture was left for another method's because it held the pointer; and
/// where the freeze spent its time, as [`log_freeze_timing`] does.
fn log_freeze_notes(frozen: &Frozen) {
    let ms = |d: Option<Duration>| d.map(snip_capture::ms);
    for (index, note) in frozen.notes().iter().enumerate() {
        let pointer = note.duplication_pointer;
        let t = note.timing;
        info!(
            monitor = index,
            method = ?note.method,
            dda_pointer_updated = pointer.map(|p| p.updated),
            dda_pointer_separate = pointer.map(|p| p.separate),
            pointer_drawn_here = pointer.map(|p| p.drawn_here),
            pointer_in_picture = note.pointer_in_picture,
            pointer_avoided = note.pointer_avoided,
            clean_ms = note.clean.ms(),
            replaced = note.clean.ms().is_some(),
            warm = t.warm,
            warm_failed = t.warm_failed,
            session_ms = ms(t.session),
            first_frame_ms = ms(t.first_frame),
            copy_ms = ms(t.copy),
            hdr = t.hdr,
            graphics_capture_ms = ms(t.graphics_capture),
            screen_copy_ms = ms(t.screen_copy),
            total_ms = snip_capture::ms(t.total),
            "instant freeze"
        );
    }
}

/// Logs where one monitor's freeze for the overlay spent its time, beside its
/// `overlay freeze` line (logged by the overlay as it shows): with `warm`, the Desktop
/// Duplication session was made ahead and `session_ms` is absent; `first_frame_ms` is the
/// wait for its first frame with a desktop image, `copy_ms` the copy out of it (with `hdr`,
/// the conversion of its half-float picture).
fn log_freeze_timing(monitor: usize, t: FreezeTiming) {
    let ms = |d: Option<Duration>| d.map(snip_capture::ms);
    info!(
        monitor,
        warm = t.warm,
        warm_failed = t.warm_failed,
        session_ms = ms(t.session),
        first_frame_ms = ms(t.first_frame),
        copy_ms = ms(t.copy),
        picture_ahead = t.picture_ahead,
        hdr = t.hdr,
        graphics_capture_ms = ms(t.graphics_capture),
        screen_copy_ms = ms(t.screen_copy),
        total_ms = snip_capture::ms(t.total),
        "overlay freeze timing"
    );
}

/// Freezes the screen for the current layout, rebuilding the overlay first when the
/// layout changed; once more with a fresh layout when a monitor went away meanwhile. `warm`,
/// the Desktop Duplication sessions made ahead, goes to the first try.
fn freeze_now(
    overlay: &mut Overlay,
    freeze: &mut FreezeFn,
    mut warm: Option<WarmDuplication>,
    options: FreezeOptions,
) -> Result<Frozen, CaptureError> {
    let mut result = Err(CaptureError::NoDisplay);
    for _ in 0..2 {
        let layout = snip_win::monitors()?;
        let device = overlay.device()?;
        result = freeze(&device, &layout, warm.take(), options);
        if !matches!(result, Err(CaptureError::NoDisplay)) {
            break;
        }
    }
    result
}
