//! What is made before it is needed, trimmed when idle and made again after a device loss.

use super::*;

/// Interactivity and the full-screen verdict at the start of the shortcut.
/// Warming the device and raising the overlay can take longer than this check lasts.
pub(super) struct PrefixCheck {
    pub(super) started: Instant,
    pub(super) foreground: isize,
    pub(super) screen: FullScreenCheck,
}

impl PrefixCheck {
    pub(super) fn reuse(
        self,
        now: Instant,
        current: impl FnOnce() -> isize,
    ) -> Option<FullScreenCheck> {
        // The foreground may have changed during the shell query and changed
        // back while preparing the overlay. Check the actual verdict too.
        (self.screen.verified_foreground() == Some(self.foreground)
            && now.saturating_duration_since(self.started) <= Duration::from_millis(100)
            && current() == self.foreground)
            .then_some(self.screen)
    }
}

/// A display's return is a chance to leave a working software fallback.
/// Windows also reports the current state at registration. Only an off
/// followed by on earns a retry, and a second off cancels a pending one.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum DeviceRetry {
    #[default]
    None,
    DisplayOff,
    Pending,
}

impl DeviceRetry {
    pub(super) fn display_on(&mut self, software: bool) -> bool {
        if *self != Self::DisplayOff {
            return false;
        }
        *self = if software { Self::Pending } else { Self::None };
        software
    }

    /// Even a prefix without duplication sessions holds the GPU priority
    /// of the current device. Keep it until the boost is returned or used.
    fn waits_for_prefix<T>(self, prefix: &Warm<T>) -> bool {
        self == Self::Pending && prefix.deadline().is_some()
    }

    pub(super) fn take_if_idle(&mut self, busy: bool) -> bool {
        if busy || *self != Self::Pending {
            return false;
        }
        *self = Self::None;
        true
    }
}

impl App {
    /// The screenshot key's modifiers are held alone (`held`), or no longer. Held, the
    /// Desktop Duplication sessions for every monitor are made now, on this thread, which
    /// owns the device; no frame is taken, so the freeze at S still gets the screen as it is
    /// then. Not while a capture is under way or Core is paused, not on the lock screen,
    /// and not over a full-screen app. Under the same rules, after a quiet spell, the
    /// overlay's first frame is painted ahead off-screen ([`prefix_warm`]).
    pub(super) fn on_prefix(&mut self, held: bool) {
        if !held {
            self.drop_warm(DropReason::Released);
            return;
        }
        if self.warm.deadline().is_some() {
            return;
        }
        let checked_at = Instant::now();
        let ready = !self.paused
            && !self.busy()
            && self.overlay.is_some()
            && snip_win::desktop_is_interactive();
        let fg_now = {
            // SAFETY: plain Win32 query returning the current foreground HWND (or null).
            unsafe { GetForegroundWindow() }.0 as isize
        };
        let check = ready.then(self.full_screen_check);
        let full_screen_app = check
            .as_ref()
            .is_some_and(FullScreenCheck::is_full_screen_app);
        if full_screen_app {
            debug!("warm duplication skipped: full-screen app in front");
        }
        // Holding Win+Shift over a game must not disturb Independent Flip or submit GPU work.
        let allowed = ready && !full_screen_app;
        let paint = allowed && self.prefix_warm.on_prefix(Instant::now());
        let overlay = &mut self.overlay;
        let mut make_sessions = || {
            if !allowed {
                return None;
            }
            let layout = snip_win::monitors().ok()?;
            let device = overlay.as_mut()?.device().ok()?;
            let mut warm = WarmDuplication::make(&device, &layout);
            // A previous overlay can still be fading. Preparation only takes
            // ownership of matching textures. The freeze overwrites them later.
            if !warm.is_empty()
                && let Some(spare) = self.spare_pictures.take()
            {
                warm = spare.attach(Some(warm));
            }
            // The textures their frames go into, too: the first frame need not wait for a new
            // texture's first use on the graphics card.
            let pictures = warm.make_pictures(&layout);
            info!(
                sessions = warm.len(),
                pictures,
                monitors = layout.monitors().len(),
                made_ms = snip_capture::ms(warm.took()),
                "warm-up: duplication sessions made ahead"
            );
            (!warm.is_empty()).then_some(warm)
        };
        let made = self
            .warm
            .on_held(ready, Instant::now(), || Some(make_sessions()));
        // A release can be in this same batch, before the next idle check.
        // The sessions can have full-size pictures even when paint is skipped.
        if self.warm.has_sessions() {
            self.idle_trim.mark_used();
        }
        // After the sessions, which the freeze needs first: the first frame's painting.
        if paint && let Some(overlay) = self.overlay.as_mut() {
            let (mode, quick_markup) = capture_choices(
                Start::Overlay(None),
                self.remembered,
                &self.settings.screenshots,
            );
            match overlay.prefix_warm(mode, quick_markup) {
                Ok(ms) => {
                    info!(ms, "warm-up: first frame painted ahead at the prefix");
                    // What it made again is given back after the idle delay if no capture
                    // follows (Win+Shift starts Windows' own shortcuts too).
                    self.idle_trim.mark_used();
                }
                Err(why) => debug!(why, "warm-up: first frame not painted at the prefix"),
            }
        }
        // The overlay's hidden windows to the top now, so its show moves nothing in the Z
        // order; first, so the pins' chromes lent next ride above them.
        if ready
            && let Some(o) = self
                .overlay
                .as_mut()
                .filter(|o| !o.is_open() && !o.is_fading())
        {
            let raised = o.raise_ahead();
            // And the priorities its show would take on the way to the first frame, plus any
            // invalidated CPU-only system look settings (safe over full-screen games).
            let boosted = o.boost_ahead();
            let look_warmed = o.warm_system_look();
            debug!(
                raised,
                boosted, look_warmed, "warm-up: the overlay's hidden windows raised at the prefix"
            );
        }
        // The pins' chromes lent to the overlay's hidden windows now, off the open's path.
        if ready
            && self.pins.count() > 0
            && let Some(o) = self
                .overlay
                .as_ref()
                .filter(|o| !o.is_open() && !o.is_fading())
        {
            self.pins.lend_ahead(&o.windows_for(&o.layout()));
        }
        self.warm_fs_check = if allowed && let Some(c) = check {
            Some(PrefixCheck {
                started: checked_at,
                foreground: fg_now,
                screen: c,
            })
        } else {
            None
        };
        // Don't keep a boost without an expiry.
        if made && !self.set_timer(WARM_TIMER, warm::LIFE) {
            self.drop_warm(DropReason::Unused);
        }
    }

    /// Does ahead what the first capture after Core starts, or after a display change,
    /// would otherwise do cold, off any capture's path: the queries
    /// the capture and its show make, one set of Desktop Duplication sessions made and
    /// dropped (no frame taken), and the overlay's queries warmed ([`Overlay::warm_up`]).
    /// One log line says what it cost.
    pub(super) fn warm_overlay(&mut self, why: &'static str) {
        if self.busy() || !snip_win::desktop_is_interactive() {
            info!(
                why,
                "warm-up: skipped; a capture is under way or the desktop is not the user's"
            );
            return;
        }
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        let started = Instant::now();
        let _ = snip_win::full_screen_game_monitor();
        let check_ms = ms_since(started);
        let duplication = Instant::now();
        let (layout, device) = (snip_win::monitors(), overlay.device());
        let sessions = match (&layout, &device) {
            (Ok(layout), Ok(device)) => WarmDuplication::make(device, layout).len(),
            _ => 0,
        };
        let duplication_ms = ms_since(duplication);
        // With an HDR monitor, the first HDR capture's converter (shaders, a context state),
        // made here rather than on that capture's key path; kept as that capture would.
        let hdr = Instant::now();
        let hdr_converter = match (&layout, &device) {
            (Ok(layout), Ok(device)) if layout.monitors().iter().any(|m| m.hdr) => {
                Some(snip_capture::warm_hdr(device))
            }
            _ => None,
        };
        let hdr_ms = ms_since(hdr);
        let queries_ms = overlay.warm_up();
        info!(
            why,
            queries_ms = check_ms + queries_ms,
            duplication_ms,
            sessions,
            hdr_converter,
            hdr_ms,
            total_ms = ms_since(started),
            "warm-up: overlay"
        );
    }

    /// The display changed: [`LAYOUT_TIMER`] is set (again), so the overlay is made for
    /// the new monitors and warmed once the changes stop.
    pub(super) fn schedule_layout_warm(&self) {
        if self.overlay.is_none() {
            return;
        }
        // On failure the next capture makes the windows cold.
        self.set_timer(LAYOUT_TIMER, LAYOUT_SETTLE);
    }

    /// [`LAYOUT_TIMER`] fired: the windows are made again when the monitors changed or
    /// they were retired ([`Overlay::retired`]), then warmed. While a capture is under way,
    /// the overlay fades out or a device change waits for a prefix, it fires again later.
    pub(super) fn on_layout_timer(&mut self) {
        if self.busy()
            || self.overlay.as_ref().is_some_and(Overlay::is_fading)
            || self.device_retry.waits_for_prefix(&self.warm)
        {
            return;
        }
        self.kill_timer(LAYOUT_TIMER);
        self.retry_display_device();
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        let retired = overlay.retired();
        let mut why = "display change";
        if let Ok(layout) = snip_win::monitors()
            && (layout != overlay.layout() || retired)
        {
            if retired {
                why = "retired windows";
            }
            if let Err(e) = overlay.rebuild(&layout) {
                // The next capture makes the windows itself, cold.
                warn!(why, "warm-up: cannot make the overlay's windows: {e}");
                return;
            }
        }
        self.warm_overlay(why);
        self.idle_trim.mark_used();
    }

    /// The warm-up timer fired: drops the sessions if they are old enough.
    pub(super) fn on_warm_timer(&mut self) {
        match self.warm.on_tick(Instant::now()) {
            Some((sessions, kept)) => {
                self.warm_fs_check = None;
                self.finish_prefix(sessions, kept, DropReason::Expired);
            }
            None if self.warm.deadline().is_none() => self.kill_timer(WARM_TIMER),
            // Fired early: it fires again.
            None => {}
        }
    }

    /// A binding ends the prefix silently. If it didn't open the overlay (for example
    /// Win+Shift+R stopped a recording), no later key-up will put these back.
    pub(super) fn release_prefix(&mut self) {
        if self.pins.lent_ahead() {
            self.pins.uncover();
        }
        if let Some(o) = self
            .overlay
            .as_mut()
            .filter(|o| !o.is_open() && !o.is_fading())
        {
            o.undo_raise_ahead();
            o.drop_boost_ahead();
        }
    }

    /// Keep at most one capture's destinations and only while they can
    /// be released by the usual idle timer.
    pub(super) fn keep_pictures(&mut self, pictures: Option<SparePictures>) {
        if pictures.is_some() && self.editors.is_empty() && !self.recorder.active() {
            self.spare_pictures = pictures;
            self.idle_trim.mark_used();
        }
    }

    /// Drops the sessions for a capture that didn't follow.
    pub(super) fn drop_warm(&mut self, reason: DropReason) {
        self.warm_fs_check = None;
        if reason == DropReason::Changed {
            self.spare_pictures = None;
        }
        if let Some((sessions, kept)) = self.warm.release(Instant::now()) {
            self.finish_prefix(sessions, kept, reason);
        }
    }

    fn finish_prefix(
        &mut self,
        sessions: Option<WarmDuplication>,
        kept: Duration,
        reason: DropReason,
    ) {
        if let Some(sessions) = sessions.filter(|_| reason != DropReason::Changed) {
            self.keep_pictures(sessions.into_pictures());
        }
        self.kill_timer(WARM_TIMER);
        self.release_prefix();
        info!(
            ?reason,
            kept_ms = snip_capture::ms(kept),
            "warm-up: prefix released"
        );
    }

    /// The tray menu that warmed the windows helper has closed: `cool` lets the GPU it took
    /// go (a window opened from the menu keeps it; the helper's vsync thread wakes on every
    /// vblank while it holds the GPU).
    pub(super) fn cool_ui_after_menu(&mut self) {
        if self.ui_warmed && !self.tray_menu.as_ref().is_some_and(TrayMenuWindow::is_open) {
            self.ui_warmed = false;
            self.open_ui(UiWindow::Cool);
        }
    }

    /// Whether a window that draws with the renderer is open, or a capture or recording is
    /// under way ([`IdleTrim::on_turn`]).
    fn renderer_in_use(&self) -> bool {
        // The overlay covers its lens; `reading`, the stage and `waiting` cover a picture
        // read back from the renderer's device and its copy, before the toast and card show.
        self.delay_pending()
            || self.reading.is_some()
            || !self.pin_flattens.is_empty()
            || self.stage.holds_windows()
            || self.waiting.toast.is_some()
            || self.waiting.card
            || self
                .overlay
                .as_ref()
                .is_some_and(|o| o.is_open() || o.is_fading())
            || !self.editors.is_empty()
            || self.preview.as_ref().is_some_and(Preview::is_open)
            || self.toast.as_ref().is_some_and(Toast::is_open)
            || self.tray_menu.as_ref().is_some_and(TrayMenuWindow::is_open)
            || self.pin_menu.as_ref().is_some_and(|m| m.1.is_open())
            || self.recorder.active()
    }

    /// Sets or kills [`IDLE_TRIM_TIMER`] as [`IdleTrim::on_turn`] says. Only a few fields
    /// are read here, after every message.
    pub(super) fn schedule_idle_trim(&mut self) {
        let in_use = self.renderer_in_use();
        self.prefix_warm.on_turn(in_use, Instant::now);
        if self.renderer.is_none() {
            return;
        }
        match self.idle_trim.on_turn(graphics_in_use(in_use, &self.warm)) {
            idle_trim::Timer::Set => {
                let set = self.set_timer(IDLE_TRIM_TIMER, idle_trim::DELAY);
                self.idle_trim.timer_set(usize::from(set));
            }
            idle_trim::Timer::Kill => self.kill_timer(IDLE_TRIM_TIMER),
            idle_trim::Timer::Keep => {}
        }
    }

    /// [`IDLE_TRIM_TIMER`] ran out: the renderer gives back what it keeps between drawings
    /// if nothing has drawn since ([`idle_trim`]).
    pub(super) fn on_idle_trim_timer(&mut self) {
        self.kill_timer(IDLE_TRIM_TIMER);
        let busy = graphics_in_use(self.renderer_in_use(), &self.warm)
            || self.device_retry.waits_for_prefix(&self.warm);
        if !self.idle_trim.on_timer(busy) {
            return;
        }
        self.retry_display_device();
        // A recording can take over the corner card without dismissing the screenshot.
        // By now any click queued for the old card has had a chance to run.
        self.forget_finished_capture();
        self.kept.trim_idle();
        self.spare_pictures = None;
        snip_capture::trim_idle();
        if let Some(overlay) = self.overlay.as_ref() {
            overlay.trim_idle();
        }
        if let Some(renderer) = self.renderer.as_ref() {
            let started = Instant::now();
            renderer.trim_idle(0, true);
            // Workaround for an Intel graphics driver timer-resolution leak (not a driver
            // fix): release any leaked per-process tick request while nothing is active.
            let timer_released = snip_win::release_timer_resolution();
            // The trim releases the resources the prefix paints to warm. This can
            // happen five seconds before the usual quiet period would expire.
            self.prefix_warm = PrefixWarm::default();
            info!(
                ms = ms_since(started),
                private_mb = idle_trim::private_mb(),
                timer_released,
                "renderer: idle memory given back"
            );
            // The driver can still be retiring the resources just unbound.
            // One later trim releases them without a wait on this thread.
            self.set_timer(DRIVER_TRIM_TIMER, idle_trim::DRIVER_DELAY);
        }
    }

    /// Run once after an idle trim, never again until another drawing
    /// and a full idle period. Skip it if a new capture has started.
    pub(super) fn on_driver_trim_timer(&mut self) {
        self.kill_timer(DRIVER_TRIM_TIMER);
        if self
            .idle_trim
            .still_idle(graphics_in_use(self.renderer_in_use(), &self.warm))
            && let Some(renderer) = self.renderer.as_ref()
        {
            let started = Instant::now();
            renderer.trim_idle(0, true);
            let timer_released = snip_win::release_timer_resolution();
            info!(
                ms = ms_since(started),
                private_mb = idle_trim::private_mb(),
                timer_released,
                "renderer: returned late driver allocations"
            );
        }
    }

    /// The overlay's windows were retired as they hid ([`Overlay::retired`]: left out of
    /// captures for a pointer-free picture, never set back): [`LAYOUT_TIMER`] is set, so
    /// they are made again and warmed off any capture's path, as after a display change.
    pub(super) fn renew_retired_overlay(&mut self) {
        if self.overlay.as_mut().is_some_and(Overlay::take_retired) {
            self.schedule_layout_warm();
        }
    }

    /// A quiet pin may still be waiting for its PNG to rebuild from.
    fn device_retry_blocked(&self) -> bool {
        self.locked == Some(true)
            || self.pins.count() != 0
            || self.pins.is_covered()
            || graphics_in_use(self.renderer_in_use(), &self.warm)
    }

    /// Wait for the new display layout to settle. If there is a capture,
    /// pin or editor, the ordinary idle trim will try once it ends.
    pub(super) fn schedule_device_retry(&mut self) {
        if self.device_retry == DeviceRetry::Pending {
            self.idle_trim.mark_used();
            if !self.device_retry_blocked() {
                self.schedule_layout_warm();
            }
        }
    }

    /// Called only from the layout and idle timers.
    fn retry_display_device(&mut self) {
        if self.device_retry != DeviceRetry::Pending {
            return;
        }
        let busy = self.device_retry_blocked();
        if !self.device_retry.take_if_idle(busy) {
            return;
        }
        let Some(renderer) = self.renderer.as_ref() else {
            return;
        };
        self.mailbox.watch.working(Work::DEVICE);
        match renderer.retry_hardware() {
            Ok(true) => {
                self.pins.defer_spare();
                self.pin_menu_slot.borrow_mut().take();
                self.toast_slot.borrow_mut().take();
                self.card_slot.borrow_mut().take();
                self.tray_menu_slot.borrow_mut().take();
                self.follow_device();
                self.prepare_transients();
            }
            Ok(false) => {}
            Err(e) => warn!("display: keeping the software device: {e}"),
        }
    }

    /// After a graphics reset one window saw first (it made the shared renderer's new
    /// device), the others make their swap chains and pictures again: every editor
    /// repaints, and a closed overlay makes its windows again. An open overlay closes as
    /// painting on its lost device fails. Only a number is compared on other turns.
    pub(super) fn follow_device(&mut self) {
        let Some(renderer) = self.renderer.as_ref() else {
            return;
        };
        let generation = renderer.generation();
        if generation == self.device_generation {
            return;
        }
        self.mailbox.watch.working(Work::DEVICE);
        self.device_generation = generation;
        if self.waiting.recovery.card_open() {
            self.preview = None;
        }
        self.waiting.recovery.interrupt();
        self.waiting.retry_delivery();
        self.spare_pictures = None;
        info!(generation, "graphics device made again: the windows follow");
        // The staging textures and the clean worker's WinRT wrapper can
        // each keep the old device alive without another capture.
        snip_capture::release_replaced_device(&renderer.device());
        // The pins' pictures were on the old device: each is made again from its PNG.
        self.pin_menu = None;
        if self.pins.count() > 0 {
            let (made, closed) = self.pins.rebuild(renderer);
            if !closed.is_empty() {
                warn!(
                    made,
                    closed = closed.len(),
                    "pin: the graphics device was lost; pins without a picture yet closed"
                );
                self.recover_masked(&closed);
            }
        }
        for e in &self.editors {
            e.follow_device();
        }
        if let Some(o) = self.overlay.as_mut().filter(|o| !o.is_open())
            && let Err(e) = o.device()
        {
            warn!("overlay: cannot follow the new graphics device: {e}");
        }
        self.idle_trim.mark_used();
    }
}
