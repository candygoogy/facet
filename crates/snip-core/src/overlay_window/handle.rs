//! What the app calls.

use super::*;

impl Overlay {
    /// Makes a renderer of its own (on the graphics card that drives the primary monitor)
    /// and one hidden window per monitor of `layout`. Call `snip_win::set_dpi_awareness`
    /// first.
    pub fn prepare(layout: &Layout) -> Result<Overlay, WinError> {
        Overlay::prepare_on(layout, Rc::new(Renderer::new(Backend::Hardware)?))
    }

    /// [`Overlay::prepare`] on `renderer`, which other windows share (Core's).
    pub(crate) fn prepare_on(layout: &Layout, renderer: Rc<Renderer>) -> Result<Overlay, WinError> {
        register_class();
        let state = Rc::new(RefCell::new(State {
            uia: Default::default(),
            built_on: renderer.generation(),
            renderer,
            hint_widths: Vec::new(),
            tip_timer_armed: Cell::new(false),
            layout: layout.clone(),
            windows: Vec::new(),
            session: None,
            exit: None,
            cursor_set: Cell::new(None),
            shown_pointer: None,
            shown_pointer_ms: None,
            cursor_fresh: Cell::new(false),
            fade_end: None,
            raised_ahead: Vec::new(),
            prepared_bar: None,
            boost_ahead: None,
            paints: 0,
            test_mode: false,
            animations_override: None,
            result: ResultSlot::default(),
            last_choices: None,
            desktop_check: snip_win::desktop_is_interactive,
            foreground: foreground_window,
            owns_window: snip_win::on_top::of_this_process,
            full_screen_check: snip_win::full_screen_app_hwnd,
            take_foreground: snip_win::take_foreground,
            restore_foreground: restore_foreground_window,
            restore_foreground_on_helper: snip_win::restore_foreground_on_helper,
            restore_gate: snip_win::ForegroundGate::new(),
            monitor_hz: late_latch::monitor_hz,
            #[cfg(test)]
            compositor_clock: Layers::compositor_clock,
            hand_back: hand_back::hand_back,
            hand_back_due: false,
            free_clip: release_cursor_clip,
            on_activation_change: None,
            place: place_window,
            shown_check: window_shown,
            presenting: Duration::ZERO,
            pictures_only: false,
            unveil_wait: Duration::ZERO,
            frame_drawn,
            clear_wait: fade::clear_wait_gpu,
            dwm_flush: fade::dwm_flush_win32,
            #[cfg(test)]
            present_immediate: false,
            show_steps: None,
            focus_now,
            set_focus,
            input_waiting,
            apply_system_cursor: apply_system_cursor_win32,
            take_foreground_on_helper: snip_win::take_foreground_on_helper,
            foreground_gate: snip_win::ForegroundGate::new(),
            foreground_pending: None,
            pending_game_pointer: None,
            cancelled_foreground: std::collections::VecDeque::new(),
            foreground_generation: 0,
            confirmed_take_generation: 0,
            current_session_id: 0,
            session_restore_revoke: snip_win::RestoreRevoke::new(),
            restore_generation: 0,
            exit_restore_pending: None,
            reusable_take_reply: None,
            reusable_restore_reply: None,
            restore_revoked: false,
            pointer_now: cursor_pos,
            window_at,
            move_cursor: nudge::move_cursor,
            move_history: snip_win::move_history_into,
            scan_wake: None,
            message_time: snip_win::message_time,
            capture_excluded: false,
            show_chrome: snip_win::demo_show_chrome(),
            retire_noted: false,
            latch: LatchTimer::new(),
            lens_clock: LatchTimer::new(),
            move_at: None,
            move_warped: false,
            move_by_clock: false,
            hover_watch: None,
            turn: None,
            frame_turns: 0,
            markup_style: default_style(),
            tools: ToolMemory::default(),
            picker_format: ColorFormat::Hex,
            picker_copy_on_click: false,
            selection_magnifier: MagnifierMode::Ctrl,
            unified_overlay: false,
            magnetic_edges: false,
            rectangle_zones: RectangleZones::Parts,
            zones_light: ZonesLight::Settled,
            pins: true,
            zone_source: None,
            zones_hint_shown: 0,
            zones_hint_changed: None,
            lens_zoom: LensZoom::X6,
            magnifier_hint_shown: 0,
            magnifier_hint_changed: None,
            ctrl_now: ctrl_held,
            magnifier_slow_pointer: true,
            slow: slow_pointer::SlowPointer::default(),
            clip: slow_pointer::Clip::default(),
            raw_input: slow_pointer::RawInput::default(),
            #[cfg(test)]
            raw_input_requested: slow_pointer::RawMode::Off,
            #[cfg(test)]
            wheel_sink_requested: false,
            video_available: false,
            video_next: false,
            record_fades: true,
            record_from_start_bar: true,
            record_bar_reveal_delay_ms: 0,
            full_screen_next: None,
            full_screen_game_next: None,
            full_screen_open_next: None,
            zone_game_next: None,
            zone_log_next: Default::default(),
            picker_next: false,
            record_quiet_game: false,
            record_countdown_override: None,
            key_from_hook: false,
            cancelled_by: None,
            closed_copy: false,
            picker_copy_format: PickerCopyFormat::Last,
            picker_last_copied: ColorFormat::Hex,
            copy_on_click_changed: None,
            extractor_options: ExtractorOptions {
                auto_copy: false,
                remove_line_breaks: true,
            },
            tool_keys: Arc::default(),
            extractor_changed: None,
            record_sound: (true, false),
            record_sound_changed: None,
            copy_text: |text, reply| copy_text_then("overlay", text, reply),
            open_address: |a| open_address_now("overlay", a),
            mouse_shift: false,
            mouse_ctrl: false,
            text: TextActions::new(false),
            text_sink: None,
            marks_px: 0,
            system_look: None,
            contrast_seen: snip_render::contrast::generation(),
            snapshot_windows: snip_capture::window_snapshot,
            last_hidden_scan_clear: false,
        }));
        let overlay = Overlay { state };
        overlay
            .state
            .borrow_mut()
            .make_windows(overlay.state_ptr())?;
        Ok(overlay)
    }

    fn state_ptr(&self) -> isize {
        Rc::as_ptr(&self.state) as isize
    }

    /// Shows the overlay over `frozen`, in `mode`, with Quick markup on or off.
    ///
    /// Does nothing when the overlay is already open or when the input
    /// desktop is not the user's (the lock screen). Rebuilds the windows first
    /// when `frozen` has another layout. `windows` are the windows Window mode can pick,
    /// front to back. It takes the keyboard focus ([`Activation::Focused`]).
    pub fn show(
        &mut self,
        frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
    ) -> Result<(), WinError> {
        self.show_with(frozen, windows, mode, quick_markup, Activation::Focused)
    }

    /// Like [`Overlay::show`], taking the focus or not as `activation` says.
    pub(crate) fn show_with(
        &mut self,
        frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_inner(
            frozen,
            windows,
            mode,
            quick_markup,
            activation,
            false,
            false,
        )
    }

    /// Like [`Overlay::show_with`] when the caller already verified
    /// [`snip_win::desktop_is_interactive`] on this turn (avoids a duplicate kernel desktop
    /// open/close on the hotkey → overlay show path).
    pub(crate) fn show_with_checked(
        &mut self,
        frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_inner(frozen, windows, mode, quick_markup, activation, true, false)
    }

    /// Like [`Overlay::show_with_checked`], using the zone worker's list on
    /// demand so frame 1 never waits on `EnumWindows` and DWM queries.
    pub(crate) fn show_with_lazy_windows(
        &mut self,
        frozen: Frozen,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_inner(
            frozen,
            Vec::new(),
            mode,
            quick_markup,
            activation,
            true,
            true,
        )
    }

    fn open_overlay(
        &mut self,
        frozen: Frozen,
        desktop_checked: bool,
        show: impl FnOnce(&mut State, Frozen) -> Result<(), WinError>,
    ) -> Result<(), WinError> {
        let ptr = self.state_ptr();
        let mut state = self.state.borrow_mut();
        if (!desktop_checked && !(state.desktop_check)()) || state.session.is_some() {
            return Ok(());
        }
        state.end_exit(false);
        // Another layout, or windows on a device lost since (an editor made the new one).
        if state.needs_windows(frozen.layout()) {
            state.rebuild(frozen.layout().clone(), ptr)?;
        }
        let shown = show(&mut state, frozen);
        if shown.is_err() {
            state.close();
        }
        shown
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "internal show entry unifying desktop-check and lazy-window flags"
    )]
    fn show_inner(
        &mut self,
        frozen: Frozen,
        windows: Vec<WindowInfo>,
        mode: Mode,
        quick_markup: bool,
        activation: Activation,
        desktop_checked: bool,
        windows_deferred: bool,
    ) -> Result<(), WinError> {
        self.open_overlay(frozen, desktop_checked, |state, frozen| {
            state.show(
                frozen,
                windows,
                mode,
                quick_markup,
                activation,
                None,
                windows_deferred,
            )
        })
    }

    /// Shows the overlay over `frozen` as the Text extractor: a rectangle
    /// only, no Quick markup, its own capture bar with `options`' switches. The text of the
    /// rectangle dragged is recognised when the drag ends; [`Overlay::take_result`] then
    /// gives [`OverlayResult::TextCopied`] with "Automatically copy text" on. Otherwise as
    /// [`Overlay::show_with`]. Text recognition must be on ([`Overlay::set_text`]).
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used only by this crate's tests")
    )]
    pub(crate) fn show_extractor(
        &mut self,
        frozen: Frozen,
        options: ExtractorOptions,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_extractor_inner(frozen, options, activation, false)
    }

    /// Like [`Overlay::show_extractor`] when the caller already verified
    /// [`snip_win::desktop_is_interactive`] on this turn.
    pub(crate) fn show_extractor_checked(
        &mut self,
        frozen: Frozen,
        options: ExtractorOptions,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_extractor_inner(frozen, options, activation, true)
    }

    fn show_extractor_inner(
        &mut self,
        frozen: Frozen,
        options: ExtractorOptions,
        activation: Activation,
        desktop_checked: bool,
    ) -> Result<(), WinError> {
        self.open_overlay(frozen, desktop_checked, |state, frozen| {
            state.extractor_options = options;
            state.show(
                frozen,
                Vec::new(),
                Mode::Rectangle,
                false,
                activation,
                Some(options),
                false,
            )
        })
    }

    /// Shows the overlay over `frozen` straight in the colour picker, as its own key
    /// (Win+Shift+C) opens it: no dim, the picker's bar at the top of the monitor under the
    /// pointer, without Back (Esc closes the overlay), and the magnifier at the pointer from
    /// the first frame. Otherwise as [`Overlay::show_with`].
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used only by this crate's tests")
    )]
    pub(crate) fn show_picker(
        &mut self,
        frozen: Frozen,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_picker_inner(frozen, activation, false)
    }

    /// Like [`Overlay::show_picker`] when the caller already verified
    /// [`snip_win::desktop_is_interactive`] on this turn.
    pub(crate) fn show_picker_checked(
        &mut self,
        frozen: Frozen,
        activation: Activation,
    ) -> Result<(), WinError> {
        self.show_picker_inner(frozen, activation, true)
    }

    fn show_picker_inner(
        &mut self,
        frozen: Frozen,
        activation: Activation,
        desktop_checked: bool,
    ) -> Result<(), WinError> {
        self.open_overlay(frozen, desktop_checked, |state, frozen| {
            state.picker_next = true;
            let shown = state.show(
                frozen,
                Vec::new(),
                Mode::Rectangle,
                false,
                activation,
                None,
                false,
            );
            state.picker_next = false;
            shown
        })
    }

    /// The Text extractor's switches when one changed on its bar since the last call, for
    /// Core to write to the settings (`[text] extractor_auto_copy`,
    /// `extractor_remove_line_breaks`).
    pub(crate) fn take_extractor_change(&mut self) -> Option<ExtractorOptions> {
        self.state.borrow_mut().extractor_changed.take()
    }

    /// The Start bar's sound switches when one changed since the last call, for Core to
    /// write to the settings (`[recording] system_sound`, `microphone`) before it makes the
    /// recording's job.
    pub(crate) fn take_record_sound_change(&mut self) -> Option<snip_ipc::AudioChanges> {
        self.state.borrow_mut().record_sound_changed.take()
    }

    /// Whether the overlay is open on its Record side. False while its state is in use.
    pub(crate) fn on_record_side(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.session.as_ref().is_some_and(Session::is_recording))
    }

    /// Whether a standing selection in combined capture mode can start recording now: lets
    /// Core pre-warm `facet-video.exe` so clicking Record hands off without a cold-start gap.
    pub(crate) fn can_record_selection(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| {
            s.session.as_ref().is_some_and(|s| {
                matches!(
                    s.mode,
                    SessionMode::Snip {
                        unified_overlay: true,
                        ..
                    }
                ) && s.selection.region().is_some()
                    && s.selection.mode() != Mode::Freeform
            })
        })
    }

    /// What Start would record now, once the selection has settled (no drag and no handle
    /// held), on the Record side or in combined capture mode: lets Core have the helper make
    /// its encoder for this size before Start. `None` otherwise, and while the state is in
    /// use. Reads only.
    pub(crate) fn settled_record_selection(&self) -> Option<crate::record_flow::RecordSelection> {
        let s = self.state.try_borrow().ok()?;
        let session = s.session.as_ref()?;
        let combined = matches!(
            session.mode,
            SessionMode::Snip {
                unified_overlay: true,
                ..
            }
        );
        if !(session.is_recording() || combined) {
            return None;
        }
        let sel = &session.selection;
        if sel.dragging_anchor().is_some()
            || sel.adjusting().is_some()
            || sel.dragging_rect().is_some()
            || sel.mode() == Mode::Freeform
        {
            return None;
        }
        let region = sel.region()?;
        let monitors = s.layout.monitors().iter().map(|m| m.bounds).collect();
        record::record_selection(region, sel.mode(), sel.picked_window(), monitors)
    }

    /// Whether the last `OverlayResult::Record` came from the dedicated Record Start bar
    /// (`true`) or from combined capture mode (`false`).
    pub(crate) fn take_record_from_start_bar(&mut self) -> bool {
        self.state.try_borrow_mut().map_or(true, |mut s| {
            std::mem::replace(&mut s.record_from_start_bar, true)
        })
    }

    /// How long `facet-video.exe` should delay revealing its settled record bar so it lands
    /// pixel-for-pixel as the overlay finishes morphing its standing mark-up toolbar.
    pub(crate) fn take_record_bar_reveal_delay_ms(&mut self) -> u32 {
        self.state
            .try_borrow_mut()
            .map_or(0, |mut s| std::mem::take(&mut s.record_bar_reveal_delay_ms))
    }

    /// Whether the last `OverlayResult::Record` targets a full-screen app/game monitor and
    /// should run with `RecordJob::quiet_game = true`.
    pub(crate) fn take_record_quiet_game(&mut self) -> bool {
        self.state
            .try_borrow_mut()
            .is_ok_and(|mut s| std::mem::take(&mut s.record_quiet_game))
    }

    /// Optional countdown override for the last `OverlayResult::Record` (`Some(false)` for
    /// instant full-monitor fallback when foreground is refused).
    pub(crate) fn take_record_countdown_override(&mut self) -> Option<bool> {
        self.state
            .try_borrow_mut()
            .ok()
            .and_then(|mut s| s.record_countdown_override.take())
    }

    /// Notes whether the next overlay session opens over a full-screen app/game (and the
    /// monitor it covers, if known), so recordings started over that monitor set
    /// `RecordJob::quiet_game = true`.
    pub(crate) fn set_full_screen_app(&mut self, full_screen_app: Option<Option<Rect>>) {
        self.state.borrow_mut().full_screen_next = full_screen_app;
    }

    /// Notes whether the next overlay session opens over a full-screen game (and its monitor
    /// rect if known), independent of `[recording] game_mode`, for foreground helper safety
    /// and per-output VRR pacing.
    pub(crate) fn set_full_screen_game(&mut self, full_screen_game: Option<Option<Rect>>) {
        self.state.borrow_mut().full_screen_game_next = full_screen_game;
    }

    /// Passes `(foreground_hwnd, is_full_screen_app)` already computed by `App::capture`
    /// before freezing, so [`State::show`] reuses it whenever the foreground has not changed
    /// instead of repeating `SHQueryUserNotificationState` / cursor / clip queries on desktop.
    pub(crate) fn set_full_screen_open_check(&mut self, check: Option<(isize, bool)>) {
        self.state.borrow_mut().full_screen_open_next = check;
    }

    /// Reads the current foreground HWND through the overlay's foreground hook (mockable in
    /// tests) so `App::capture` can verify the bound game HWND is still in front after freeze.
    pub(crate) fn current_foreground(&self) -> isize {
        (self.state.borrow().foreground)()
    }

    /// True when `hwnd` is one of this overlay's windows or another window owned by Facet.
    pub(crate) fn owns_app_window(&self, hwnd: isize) -> bool {
        let state = self.state.borrow();
        state.is_app_hwnd(hwnd)
    }

    /// Notes the full-screen game's window (its zones id) the next session opens over
    /// without the focus: for that session no zone lights over it and none of its parts are
    /// asked for, until Space; `None` otherwise.
    pub(crate) fn set_zone_game(&mut self, window: Option<u64>) {
        self.state.borrow_mut().zone_game_next = window;
    }

    /// Signals that `facet-video.exe` has shown its recording chrome, releasing any active
    /// recording hand-off hold so the overlay dim lifts smoothly underneath the live
    /// recording border.
    pub(crate) fn release_record_hold(&mut self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.release_record_hold();
        }
    }

    /// Aborts an active recording hand-off hold immediately when recording fails to start,
    /// skipping the minimum hold duration so the overlay does not finish morphing into a
    /// fake counting Record bar.
    pub(crate) fn cancel_record_hold(&mut self) {
        if let Ok(mut s) = self.state.try_borrow_mut() {
            s.cancel_record_hold();
        }
    }

    /// Whether the overlay is open. Not while it fades out after closing: a new capture can
    /// start then (call [`Overlay::end_exit`] before its freeze).
    pub fn is_open(&self) -> bool {
        self.state.borrow().session.is_some()
    }

    /// Keep a deferred opening separate from normal first-frame measurements.
    pub(crate) fn note_deferred(&self, trigger: Option<Instant>) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(s) = state.session.as_mut().filter(|s| s.windows_hidden) else {
            return false;
        };
        let now = Instant::now();
        s.deferred_times = Some((trigger.unwrap_or(now), now));
        true
    }

    /// The windows a show over `layout` opens on, each with its monitor's bounds, for pins'
    /// chromes to be lent to ([`crate::pin::PinManager::cover`]); none when the show makes
    /// them first, or none are made yet.
    pub(crate) fn windows_for(&self, layout: &Layout) -> Vec<(isize, Rect)> {
        let state = self.state.borrow();
        if state.windows_unfit(layout) != (false, false) {
            return Vec::new();
        }
        state
            .windows
            .iter()
            .map(|w| (w.hwnd.0 as isize, w.monitor.bounds))
            .collect()
    }

    /// Makes the windows for `layout` now when a show over it would make them first (another
    /// layout, a device lost since, windows missing: [`State::needs_windows`]), so what is
    /// lent to them ahead of the show ([`Overlay::windows_for`]) is lent to the windows that
    /// show. Nothing while the overlay is open.
    pub(crate) fn ready_windows(&mut self, layout: &Layout) -> Result<(), WinError> {
        let ptr = self.state_ptr();
        let mut state = self.state.borrow_mut();
        let (stale, missing) = state.windows_unfit(layout);
        if state.session.is_some() || !(stale || missing) {
            return Ok(());
        }
        info!(
            stale,
            missing, "overlay: windows made again ahead of the show, for what is lent to them"
        );
        state.rebuild(layout.clone(), ptr)
    }

    /// Whether the overlay fades out after closing (see [`Overlay::end_exit`]).
    pub(crate) fn is_fading(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.exit.is_some())
    }

    /// Whether the fade after the overlay closed still has a frame of its own to present:
    /// the one without the bars and marks, on a window whose display could not take it
    /// when the overlay closed. After it, the compositor runs the fade with no more frames,
    /// and the UI thread is free for other windows.
    ///
    /// While the Text extractor's glow is held after it closed ([`State::finish_held`]), the
    /// frames that turn it are the overlay's own: only the first one, its bar starting to
    /// fade out, is needed, so the toast comes in over the bar as it goes (a cross-fade) as
    /// soon as the text is on the clipboard.
    pub(crate) fn exit_needs_frames(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| match &s.exit {
            None => false,
            Some(e) if e.held.is_some() => s.windows.iter().any(|w| {
                w.image.is_some()
                    && !w
                        .marks
                        .presented
                        .as_ref()
                        .is_some_and(Footprint::shows_exit)
            }),
            Some(_) => s.animating(),
        })
    }

    /// Ends the fade after the overlay closed, if one runs: the windows hide now, and this
    /// waits until the screen no longer shows them. Call it before a freeze, which would
    /// get them in the picture, and before a modal dialog, during which the fade's frames
    /// would stop.
    pub(crate) fn end_exit(&mut self) {
        let ended = self
            .state
            .try_borrow_mut()
            .is_ok_and(|mut state| state.end_exit(false));
        if ended {
            // SAFETY: plain call. On failure the next composition comes on its own anyway.
            let _ = unsafe { DwmFlush() };
        }
    }

    /// How the open overlay was shown; `None` when it is closed.
    pub(crate) fn activation(&self) -> Option<Activation> {
        self.state.borrow().session.as_ref().map(|s| s.activation)
    }

    /// True while an open focused overlay is waiting on a helper-thread foreground
    /// acquisition over a full-screen game: Core must route `Esc` through the keyboard hook
    /// until ownership arrives or the acquisition is cancelled so `Esc` never reaches the game.
    pub(crate) fn wants_hook_escape(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|state| state.wants_hook_escape())
    }

    /// Registers a callback invoked whenever an open session's [`Activation`] changes
    /// (`Unfocused` <-> `Focused`), e.g. on cursor-trap breakout or focus fallback.
    /// The callback must not re-enter the overlay.
    pub(crate) fn set_on_activation_change(&mut self, on_change: impl Fn(Activation) + 'static) {
        self.state.borrow_mut().on_activation_change = Some(Box::new(on_change));
    }

    /// Whether the open overlay's arrows move a rectangle: its keyboard selection runs, or
    /// a rectangle stands selected with no button held. The keyboard hook then routes
    /// Ctrl+arrows to it too (their 10 px step), for an overlay without the focus.
    pub(crate) fn keyboard_selecting(&self) -> bool {
        self.state.try_borrow().is_ok_and(|state| {
            state
                .session
                .as_ref()
                .is_some_and(|s| s.selection.arrow_rect().is_some() && s.press.is_none())
        })
    }

    pub(crate) fn text_selecting(&self) -> bool {
        self.state.try_borrow().is_ok_and(|state| {
            state
                .session
                .as_ref()
                .is_some_and(|s| !s.is_picker() && s.markup.scan_text_on())
        })
    }

    /// A key press from the keyboard hook, for an overlay shown [`Activation::Unfocused`],
    /// or `Esc` during (and right across the reply transition of) a pending game foreground
    /// acquisition, which gets no window key messages until ownership arrives. Ignored when
    /// the overlay is closed or has normal desktop focus. Afterwards [`Overlay::take_result`]
    /// tells whether it closed.
    pub(crate) fn on_hook_key(&mut self, key: OverlayKey) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        let is_escape = key.vk == VK_ESCAPE.0;
        let allow = state
            .session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Unfocused || is_escape);
        if !allow {
            return;
        }
        // Single foreground guard before accepting any game-routed hook key:
        // - Ordinary desktop sessions (`!needs_bound_guard()`) run directly.
        // - Game sessions verify worker slots (readiness first, then observations) and live
        //   foreground: Foreign cancels immediately, Unknown permits Esc only.
        if state.needs_bound_guard() && !state.guard_game_input(is_escape) {
            return;
        }
        let mods = Mods {
            ctrl: key.ctrl,
            shift: key.shift,
            alt: key.alt,
        };
        // The hook passes Ctrl itself through. Take the painted target before
        // syncing the modifier, and only on the first chord of this hold.
        state.key_from_hook = true;
        if key.ctrl
            && !key.ctrl_used
            && (!key.shift || key.vk == u16::from(b'C'))
            && state.image_key(key.vk)
        {
            state.hold_zone_shortcut();
        }
        state.on_ctrl(key.ctrl);
        state.on_key(key.vk, mods);
        state.key_from_hook = false;
        // The hook sees no key's end: each key says the size it left.
        state.sync_uia(true);
    }

    /// Closes the overlay as cancelled, as Esc does, when it is open: the session locked,
    /// the PC sleeps, the display changed... (see [`CloseReason`]). Logs `reason` once.
    /// Afterwards [`Overlay::take_result`] gives [`OverlayResult::Cancelled`].
    pub(crate) fn cancel(&mut self, reason: CloseReason) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.cancel(reason);
        }
    }

    /// How the overlay ended, with the frozen screen to read the region from, once; `None`
    /// while it is open or after the result was taken.
    pub fn take_result(&mut self) -> Option<(OverlayResult, Frozen)> {
        self.finish_copy_exit();
        self.take_delivery()
            .map(|(result, source)| (result, source.frozen))
    }

    /// Like [`Self::take_result`], keeping any readback the exit already started.
    pub(crate) fn take_delivery(&mut self) -> Option<(OverlayResult, CaptureSource)> {
        self.state.borrow_mut().result.take()
    }

    /// Whether the `Copy` just taken was finished because something other than the user
    /// closed the overlay ([`CloseReason::finishes_drawing`]); once.
    pub(crate) fn take_closed_copy(&mut self) -> bool {
        std::mem::take(&mut self.state.borrow_mut().closed_copy)
    }

    /// True when the most recently closed overlay session's background monitor scan finished
    /// and confirmed no window over the desktop had a capture-hiding display affinity.
    pub(crate) fn hidden_scan_was_clear(&self) -> bool {
        self.state.borrow().last_hidden_scan_clear
    }

    /// The colour picker's "Copy on click" and its format, from the settings: the next
    /// picker starts with them.
    pub(crate) fn set_picker_options(&mut self, copy_on_click: bool, format: PickerCopyFormat) {
        let mut s = self.state.borrow_mut();
        s.picker_copy_on_click = copy_on_click;
        s.picker_copy_format = format;
    }

    /// The capture bar's Snip and Record switch for the next capture: shown with
    /// `available` (`[recording] enabled`), and the overlay opening on its Record side with
    /// `record` (Win+Shift+R, Record, `facet.exe record`).
    pub(crate) fn set_video(&mut self, available: bool, record: bool) {
        let mut s = self.state.borrow_mut();
        s.video_available = available;
        s.video_next = available && record;
    }

    /// The Start bar's sound switches for the next capture, from the settings
    /// (`[recording] system_sound`, `microphone`).
    pub(crate) fn set_record_sound(&mut self, system_sound: bool, microphone: bool) {
        self.state.borrow_mut().record_sound = (system_sound, microphone);
    }

    /// Whether the next recording counts down (`[recording] countdown`): the overlay then
    /// fades out after Start, else it hides at once ([`State::start_recording`]).
    pub(crate) fn set_record_countdown(&mut self, countdown: bool) {
        self.state.borrow_mut().record_fades = countdown;
    }

    /// The magnifier while selecting, from the settings (`[screenshots]
    /// selection_magnifier`), for the next capture: off, while Ctrl is held, or when the
    /// pointer slows down.
    pub(crate) fn set_selection_magnifier(&mut self, mode: MagnifierMode) {
        self.state.borrow_mut().selection_magnifier = mode;
    }

    /// Combined capture mode, from the settings (`[screenshots] unified_overlay`), for the
    /// next capture: keeps a screenshot selection standing with its toolbar and "Start
    /// recording" even when Quick mark-up is off.
    pub(crate) fn set_unified_overlay(&mut self, enabled: bool) {
        self.state.borrow_mut().unified_overlay = enabled;
    }

    /// Whether selection edges snap magnetically to nearby window and high-contrast image
    /// borders (`[screenshots] magnetic_edges`), for the next capture. Off by default.
    pub(crate) fn set_magnetic_edges(&mut self, enabled: bool) {
        self.state.borrow_mut().magnetic_edges = enabled;
    }

    /// What a hover in Rectangle mode lights and a click takes (`[screenshots]
    /// rectangle_zones`), for the next capture.
    pub(crate) fn set_rectangle_zones(&mut self, zones: RectangleZones) {
        self.state.borrow_mut().rectangle_zones = zones;
    }

    /// When a zone lights in Rectangle mode (`[screenshots] zones_light`), for the next
    /// capture.
    pub(crate) fn set_zones_light(&mut self, light: ZonesLight) {
        self.state.borrow_mut().zones_light = light;
    }

    /// Pin to screen (`[screenshots] pins`), for the next capture: off, Quick markup has no
    /// Pin button and Ctrl+T does nothing.
    pub fn set_pins(&mut self, on: bool) {
        self.state.borrow_mut().pins = on;
    }

    /// Where Rectangle mode's zones come from: Core starts one [`snip_capture::ZoneSource`]
    /// and keeps it for the overlay's life.
    pub(crate) fn set_zone_source(&mut self, source: Box<dyn ZoneProvider>) {
        self.state.borrow_mut().zone_source = Some(source);
    }

    /// The key press of a capture that may show zones, before the freeze: the zone
    /// source lists the top-level windows now ([`ZoneProvider::windows_ahead`]). Never
    /// waits; nothing while the overlay is open.
    pub(crate) fn zone_windows_ahead(&self) {
        let mut state = self.state.borrow_mut();
        if state.session.is_some() {
            return;
        }
        if let Some(zones) = state.zone_source.as_mut() {
            zones.windows_ahead();
        }
    }

    /// The capture asked for at the key press opens no overlay after all (an instant game
    /// recording, a failed freeze): the window list of [`Overlay::zone_windows_ahead`] is
    /// dropped, so no later capture takes it as its own. Nothing while the overlay is open.
    pub(crate) fn drop_zone_windows_ahead(&self) {
        let mut state = self.state.borrow_mut();
        if state.session.is_some() {
            return;
        }
        if let Some(zones) = state.zone_source.as_mut() {
            zones.drop_ahead();
        }
    }

    /// Whether a zone source was given ([`Overlay::set_zone_source`]).
    pub(crate) fn has_zone_source(&self) -> bool {
        self.state.borrow().zone_source.is_some()
    }

    /// How many times the hint about the wheel over zones has shown, from the settings
    /// (`[screenshots] zones_hint_shown`).
    pub(crate) fn set_zones_hint_shown(&mut self, times: u8) {
        self.state.borrow_mut().zones_hint_shown = times;
    }

    /// That hint's count, when it changed since the last call (it showed, or the wheel
    /// stepped a level): for Core to write to the settings.
    pub(crate) fn take_zones_hint_change(&mut self) -> Option<u8> {
        self.state.borrow_mut().zones_hint_changed.take()
    }

    /// Whether Ctrl's lens slows the pointer to a quarter, from the settings
    /// (`[screenshots] magnifier_slow_pointer`), for the next capture.
    pub(crate) fn set_magnifier_slow_pointer(&mut self, on: bool) {
        self.state.borrow_mut().magnifier_slow_pointer = on;
    }

    /// How many times the hint about Ctrl has shown, from the settings (`[screenshots]
    /// magnifier_hint_shown`).
    pub(crate) fn set_magnifier_hint_shown(&mut self, times: u8) {
        self.state.borrow_mut().magnifier_hint_shown = times;
    }

    /// The hint's count, when it changed since the last call (it showed, or Ctrl showed the
    /// lens): for Core to write to the settings.
    pub(crate) fn take_magnifier_hint_change(&mut self) -> Option<u8> {
        self.state.borrow_mut().magnifier_hint_changed.take()
    }

    /// Text recognition, from the settings (`[text] enabled`): with `enabled` the next
    /// capture's capture bar has "Text extractor" and its toolbar has "Scan text"; without
    /// it the text tools are hidden and no scan starts. Recognition results go to `sink`,
    /// for Core to hand to [`Overlay::text_done`].
    pub(crate) fn set_text(&mut self, enabled: bool, sink: TextSink) {
        let mut s = self.state.borrow_mut();
        s.text.set_enabled(enabled);
        s.text_sink = Some(sink);
    }

    /// Whether solid lines over a word hide it in a copy, from the settings (`[text]
    /// pen_hides_words`).
    pub(crate) fn set_pen_hides(&mut self, on: bool) {
        let mut s = self.state.borrow_mut();
        s.text.set_pen_hides(on);
        if s.session.is_some() && !s.text.qr().is_empty() {
            s.redraw();
        }
    }

    /// The Text extractor's switches, from the settings (`[text] extractor_auto_copy`,
    /// `extractor_remove_line_breaks`), used when Text extractor is opened from the capture
    /// bar.
    pub(crate) fn set_extractor_options(&mut self, options: ExtractorOptions) {
        self.state.borrow_mut().extractor_options = options;
    }

    /// The keys that open the capture bar's tools from anywhere, from the settings
    /// (`[shortcuts]`): the next capture's bar shows them.
    pub(crate) fn set_tool_keys(&mut self, keys: ToolKeys) {
        let mut s = self.state.borrow_mut();
        if *s.tool_keys != keys {
            s.tool_keys = Arc::new(keys);
        }
    }

    /// A recognition's result, delivered through the sink of [`Overlay::set_text`]: kept
    /// only when it belongs to the scan still running.
    pub(crate) fn text_done(&mut self, done: snip_ocr::Done) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.text_done(done);
        }
    }

    /// Takes a text copy's answer and any pixels ready for the recogniser,
    /// without waiting for the clipboard or the graphics card.
    pub(crate) fn poll_text(&mut self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.poll_text_copy();
            state.poll_scan();
        }
    }

    /// Whether a scan's pixels are on their way back ([`Overlay::poll_text`] takes them).
    pub(crate) fn text_reading(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.session.as_ref().is_some_and(|s| s.scan.reading.is_some()))
    }

    /// The tool memory Core shares with the editors: the next capture starts with the tool
    /// it gives, and tools chosen on the toolbar are remembered in it.
    pub(crate) fn set_tool_memory(&mut self, memory: &ToolMemory) {
        self.state.borrow_mut().tools = memory.clone();
    }

    /// The "Copy on click" toggle's new state when it changed on the picker's bar since the
    /// last call, for Core to write to the settings.
    pub(crate) fn take_copy_on_click_change(&mut self) -> Option<bool> {
        self.state.borrow_mut().copy_on_click_changed.take()
    }

    /// The mode and the Quick markup state when the overlay last closed, for Core to
    /// remember.
    pub(crate) fn last_choices(&self) -> Option<(Mode, bool)> {
        self.state.borrow().last_choices
    }

    /// Makes the windows again for `layout`. Closes the overlay first, as
    /// cancelled, if it is open.
    pub fn rebuild(&mut self, layout: &Layout) -> Result<(), WinError> {
        let ptr = self.state_ptr();
        self.state.borrow_mut().rebuild(layout.clone(), ptr)
    }

    /// The monitors the windows are made for.
    pub fn layout(&self) -> Layout {
        self.state.borrow().layout.clone()
    }

    /// Runs the first capture's cold queries in advance and returns the elapsed milliseconds.
    /// Showing and hiding even an inactive window blocked pop-ups until Facet exited,
    /// including Windows Terminal's new-tab menu and right-click paste and File Explorer's
    /// address bar. Running the queries alone warms the first capture just as well.
    pub(crate) fn warm_up(&mut self) -> f64 {
        self.state.borrow_mut().warm_up()
    }

    /// Whether the windows are retired: closed and hidden, but left out of captures for a
    /// pointer-free picture that was still pending. They are never set back to `WDA_NONE`
    /// (after that, other programs' pop-ups stopped opening): Core makes them
    /// again with [`Overlay::rebuild`] when idle. Until then a capture still opens on them,
    /// out of other programs' screen recordings.
    pub(crate) fn retired(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.capture_excluded && s.session.is_none() && s.exit.is_none())
    }

    /// True once after the windows were retired ([`Overlay::retired`]), for Core to
    /// schedule their replacement.
    pub(crate) fn take_retired(&mut self) -> bool {
        std::mem::take(&mut self.state.borrow_mut().retire_noted)
    }

    /// Where the last show spent its time.
    #[cfg(test)]
    pub(crate) fn show_steps(&self) -> Option<ShowSteps> {
        self.state.borrow().show_steps
    }

    /// The Direct3D device to freeze the screen with. After a graphics reset, the shared
    /// renderer's device (unless an editor made it already) and the windows are made again
    /// first, so the device changes: ask before every freeze.
    pub fn device(&mut self) -> Result<ID3D11Device, WinError> {
        let ptr = self.state_ptr();
        let mut state = self.state.borrow_mut();
        if state.renderer.device_lost() || state.built_on != state.renderer.generation() {
            crate::app::rebuilding_device();
            state.renderer.recover_if_lost()?;
        }
        if state.built_on != state.renderer.generation() {
            let layout = state.layout.clone();
            state.rebuild(layout, ptr)?;
        }
        Ok(state.renderer.device())
    }

    /// The renderer, to make other windows' targets with, such as the corner preview's.
    /// Call [`Overlay::device`] first after a possible graphics reset.
    pub fn renderer(&self) -> Ref<'_, Renderer> {
        Ref::map(self.state.borrow(), |s| s.renderer.as_ref())
    }

    /// Replaces the check of the input desktop (`snip_win::desktop_is_interactive`): for
    /// tests of the lock-screen case.
    pub fn set_desktop_check(&mut self, check: fn() -> bool) {
        self.state.borrow_mut().desktop_check = check;
    }

    /// The window handles, one per monitor in layout order.
    pub fn window_handles(&self) -> Vec<isize> {
        let state = self.state.borrow();
        state.windows.iter().map(|w| w.hwnd.0 as isize).collect()
    }

    /// The size of window `index`'s swap chain.
    pub fn window_size(&self, index: usize) -> Option<Size> {
        self.state
            .borrow()
            .windows
            .get(index)
            .map(|w| w.pacer().size())
    }

    /// While an animation runs, the handles to wait on for the next frame, one per window
    /// that still needs frames; `None` when nothing moves. Wait on them together with the
    /// message queue, then call [`Overlay::on_frame`]. Valid until the next message is
    /// handled.
    ///
    /// The dim's fades take no frames: the compositor runs them, and a window timer ends
    /// them (the windows hide after the exit's).
    ///
    /// Each window waits for its swap chain's signal, during a drag too: input never takes
    /// it then ([`present_decision`]), and input presents at once on a window whose signal was
    /// taken with no frame since. Such a window, when an animation still needs a frame,
    /// waits for the compositor's next frame (the signal would not come).
    ///
    /// During a drag, a window whose late-latched frame waits for its time is woken by the
    /// latch timer instead ([`late_latch`]).
    ///
    /// While a drag whose frames read the pointer is held ([`State::catches_up`]), every
    /// window waits for its next frame (its signal, or the compositor's clock once that is
    /// taken) even when no move message came: the frame reads the pointer then and shows it
    /// if it moved, so under load the frames no longer wait for late messages. An unmoved pointer presents nothing.
    pub fn frame_waits(&self) -> Option<Vec<HANDLE>> {
        let mut waits = Vec::new();
        self.push_frame_waits(&mut waits).then_some(waits)
    }

    /// Releases pooled backdrop surfaces kept across warm captures, and the last session's
    /// zones, once the renderer goes idle.
    pub(crate) fn trim_idle(&self) {
        let mut state = self.state.borrow_mut();
        state.prepared_bar = None;
        for w in &mut state.windows {
            w.backdrop.trim_idle();
            commit_idle_releases(
                [
                    w.line_release(),
                    w.selection_line_release(),
                    w.underlay_release(),
                    w.hint_release(),
                ],
                || w.stack.commit(),
            );
        }
        if let Some(zones) = state.zone_source.as_mut() {
            zones.trim_idle();
        }
    }

    /// Appends unique frame wait handles for this overlay into `waits`, returning `true` when
    /// the overlay wants frame turns (even if `waits` receives no handles, e.g. unpaced
    /// targets). Lets the main loop reuse one `Vec<HANDLE>` across 240 Hz frames.
    pub(crate) fn push_frame_waits(&self, waits: &mut Vec<HANDLE>) -> bool {
        let state = self.state.borrow();
        // The lens's next moment comes in the same wait, whatever else animates (with
        // nothing, [`Overlay::lens_clock`] has the loop's wait take it).
        if let Some(h) = state.lens_clock_wait() {
            waits.push(h);
        }
        let latch_active = state.latch_active();
        let hover_latches = state.hover_latches();
        let watching = state.watching();
        let frame_driven = state.frame_driven();
        let polling = state.catches_up();
        if !state.animating() && !watching && !polling {
            return false;
        }
        let mut latched = false;
        let mut need_clock = watching;
        for w in &state.windows {
            // Cooldown latches stay in `frame_waits()` independently of `latch_active`
            // (hover/drag latching) so releasing into Quick markup inside a cooldown still
            // wakes the loop when the cooldown expires.
            let cooldown_held = w
                .latch
                .is_some_and(|l| !l.due && l.kind == LatchKind::Cooldown && w.stale);
            let hover_held = latch_active
                && w.latch
                    .is_some_and(|l| !l.due && l.kind == LatchKind::Hover);
            let hover_check = hover_latches && w.hover_check.is_some();
            let held = cooldown_held || hover_held;
            latched |= held || hover_check;
            let needs = !held && (w.stale || polling);
            if !needs {
                continue;
            }
            // A signal taken with no frame since will not come again until one is presented,
            // and a window animating only DirectComposition layers (zone-line flight / light
            // cover) needs no marks swap-chain present: pace both on the compositor clock so
            // they never stall behind the marks swap chain under GPU load.
            if w.signal_taken || (!frame_driven && !w.marks_waiting) {
                need_clock = true;
            } else if let Some(h) = w.pacer().frame_waitable()
                && !waits.contains(&h)
            {
                // A wait may not list a handle twice.
                waits.push(h);
            }
        }
        if latched
            && let Some(timer) = &state.latch
            && !waits.contains(&timer.handle())
        {
            waits.push(timer.handle());
        }
        if need_clock
            && let Some(h) = snip_render::window::transient::request_frame()
            && !waits.contains(&h)
        {
            waits.push(h);
        }
        true
    }

    /// The lens's clock while it is set ([`State::arm_lens_timer`]): a wait of the loop
    /// with nothing animating waits on it beside the messages, and calls
    /// [`Overlay::on_lens_clock`] when it signals. `None` while nothing is due.
    pub(crate) fn lens_clock(&self) -> Option<HANDLE> {
        self.state.try_borrow().ok()?.lens_clock_wait()
    }

    /// The loop's wait took the lens's clock signal ([`Overlay::lens_clock`]).
    pub(crate) fn on_lens_clock(&mut self) {
        self.state.borrow_mut().on_lens_clock(Instant::now());
    }

    /// Paints the next animation frame of each window that can show one: the window whose
    /// handle from [`Overlay::frame_waits`] signalled (the wait took that signal), and any
    /// other already ready. With `None` (the wait timed out), still only those that can take
    /// a frame without blocking. The fade out ends by a window timer once its time is over,
    /// even if a display never took its frame.
    pub fn on_frame(&mut self, signalled: Option<HANDLE>) {
        self.state.borrow_mut().on_frame(signalled);
    }

    /// [`Overlay::on_frame`], told how the loop's turn came (`turn`): for the breakdown of
    /// a drag's late frames in its log.
    pub(crate) fn on_frame_timed(&mut self, signalled: Option<HANDLE>, turn: FrameTurn) {
        let mut state = self.state.borrow_mut();
        state.turn = Some(turn);
        state.on_frame(signalled);
        state.turn = None;
    }

    /// Whether the overlay's frames follow a drag that catches the pointer up at its frame
    /// ([`State::catches_up`]): a turn of the loop woken by a frame signal then paints them
    /// before it handles the messages ([`paints_first`]).
    pub(crate) fn catches_up(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.catches_up())
    }

    /// Whether Window mode (or the colour picker) is actively watching the live pointer at
    /// each frame signal ([`State::watching`]): painting first on frame signals lets
    /// [`State::watch_pointer`] sample `GetCursorPos` and present before queued `WM_MOUSEMOVE`
    /// backlog drains.
    pub(crate) fn watching(&self) -> bool {
        self.state.try_borrow().is_ok_and(|s| s.watching())
    }

    /// Whether a turn of the loop woken by a frame signal paints the entrance's frame
    /// before the messages waiting ([`State::entrance_paints_first`]).
    pub(crate) fn entrance_paints_first(&self) -> bool {
        self.state
            .try_borrow()
            .is_ok_and(|s| s.entrance_paints_first())
    }
}

/// The window with the keyboard focus on this thread, 0 for none.
fn focus_now() -> isize {
    // SAFETY: a plain query of this thread's focus.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() }.0 as isize
}

/// Gives the keyboard focus to `hwnd`, a window of this thread.
fn set_focus(hwnd: isize) {
    // SAFETY: a plain call; a window of another thread or a gone one makes it fail harmlessly.
    let _ = unsafe {
        windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(HWND(
            hwnd as *mut core::ffi::c_void,
        )))
    };
}

/// Whether input (keys, buttons, moves, raw input) waits in this thread's queue: the high
/// word of `GetQueueStatus` (the types in the queue now). The loop's waits use
/// `MWMO_INPUTAVAILABLE`, so the "new input" state this call clears changes none of them.
fn input_waiting() -> bool {
    // SAFETY: a plain query of this thread's queue.
    let status = unsafe { GetQueueStatus(QS_INPUT) };
    status >> 16 != 0
}

/// Whether a turn of the loop paints its frame before the messages waiting: when a handle
/// signalled (`signalled`; not on a timeout or for messages alone) while the overlay's
/// frames follow a drag (`dragging`). A drag's frame reads the pointer where it is then, so
/// queued moves would only delay the frame. Handling them right after it bounds the
/// input delay to one frame.
pub(crate) fn paints_first(signalled: bool, dragging: bool) -> bool {
    signalled && dragging
}

impl Drop for Overlay {
    fn drop(&mut self) {
        let mut state = self.state.borrow_mut();
        state.close();
        state.destroy_windows();
        // The next read back is not coming: what is kept for it would hold the device.
        snip_capture::release_staging_of(&state.renderer.device());
    }
}
