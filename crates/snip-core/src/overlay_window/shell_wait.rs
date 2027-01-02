//! Opening over Start, Search or a game: the shell timer, activation and the cursor trap.

use super::*;

/// Arms the shell-surface check on `target` (the foreground was refused: a shell surface,
/// Start or Search, may be up above the overlay); the timer's first tick looks, off the
/// first frame's path. False, and no check, when the timer cannot be set: the overlay stays
/// as before, its keys from the hook.
pub(super) fn arm_shell_check(s: &mut Session, target: HWND) -> bool {
    s.shell = ShellCheck::Pending {
        target: target.0 as isize,
    };
    // SAFETY: our own window; no callback, so WM_TIMER is posted to it.
    if unsafe { SetTimer(Some(target), SHELL_TIMER, shell::DISMISS_EVERY_MS, None) } == 0 {
        s.shell = ShellCheck::Idle;
        false
    } else {
        true
    }
}

impl State {
    /// The timer's check that the open overlay can still be seen and used: see
    /// [`watch_step`]. The input desktop is checked too, in case the session notices are
    /// missing.
    pub(super) fn watch(&mut self) {
        if self.session.is_none() {
            return;
        }
        if !(self.desktop_check)() {
            self.cancel(CloseReason::DesktopSwitched);
            return;
        }
        self.focus_moved((self.foreground)(), true);
        self.repair_focus();
        // A lost worker message must not leave the edge grid waiting past its deadline.
        self.take_clean();
    }

    /// Notifies Core (`on_activation_change`) so the keyboard hook's routing stays in sync,
    /// and takes the wheel from the program in front, or gives it back, to match
    /// ([`State::sync_wheel_sink`]).
    pub(super) fn notify_activation(&mut self, activation: Activation) {
        self.cancel_zone_shortcut();
        if let Some(cb) = self.on_activation_change.as_ref() {
            cb(activation);
        }
        self.sync_wheel_sink();
    }

    /// Re-notifies Core to re-sync hook routing (for instance when `wants_hook_escape` turns
    /// off after a pending game acquisition finishes) without touching the active activation.
    pub(super) fn notify_routing_changed(&self) {
        if let Some(cb) = self.on_activation_change.as_ref() {
            let activation = self
                .session
                .as_ref()
                .map_or(Activation::Focused, |s| s.activation);
            cb(activation);
        }
    }

    /// True when `hwnd` is one of this overlay's own windows.
    pub(super) fn is_overlay_hwnd(&self, hwnd: isize) -> bool {
        hwnd != 0 && self.windows.iter().any(|w| w.hwnd.0 as isize == hwnd)
    }

    /// True when `hwnd` belongs to this overlay or another Facet window.
    pub(super) fn is_app_hwnd(&self, hwnd: isize) -> bool {
        self.is_overlay_hwnd(hwnd) || (hwnd != 0 && (self.owns_window)(hwnd))
    }

    /// Binds an open session to a verified full-screen game HWND (e.g. when Start/shell
    /// dismisses back to a game), recording the off-UI-thread restore policy for promotion,
    /// repair, and exit. Refuses unverifiable (`0` or Facet) handles.
    pub(super) fn adopt_game_window(&mut self, game_hwnd: isize) {
        if game_hwnd == 0 || self.is_app_hwnd(game_hwnd) {
            return;
        }
        let game_monitor = self
            .session
            .as_ref()
            .and_then(|s| self.windows.get(s.bar_window))
            .or_else(|| self.windows.first())
            .map(|w| w.monitor.bounds);
        if let Some(s) = self.session.as_mut() {
            s.shown_over = game_hwnd;
            s.restore_over_game = true;
            s.restore_allowed = !self.restore_revoked && !self.session_restore_revoke.is_revoked();
            s.open_full_screen_app = (game_hwnd, true);
            if s.full_screen_game.is_none() {
                s.full_screen_game = Some(game_monitor);
            }
        }
    }

    /// Whether the wheel is the overlay's by a hook ([`snip_win::WheelSink`]): while the
    /// session is open without the focus, the program in front (a full-screen game) would
    /// get it otherwise, through its focus window and raw input.
    pub(super) fn wants_wheel_sink(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Unfocused)
    }

    /// Installs the wheel hook while [`State::wants_wheel_sink`], removes it once not (a
    /// test overlay never installs one). Installing never waits for the hook.
    pub(super) fn sync_wheel_sink(&mut self) {
        let wants = self.wants_wheel_sink();
        #[cfg(test)]
        {
            self.wheel_sink_requested = wants;
        }
        let wants = wants && !self.test_mode;
        let target = self.windows.first().map(|w| w.hwnd.0 as isize);
        let Some(s) = self.session.as_mut() else {
            return;
        };
        match (wants, s.wheel_sink.is_some(), target) {
            (true, false, Some(target)) => match snip_win::WheelSink::install(target, WHEEL_FEED) {
                Ok(sink) => s.wheel_sink = Some(sink),
                Err(e) => warn!("overlay: the wheel stays with the program in front: {e}"),
            },
            (false, true, _) => s.wheel_sink = None,
            _ => {}
        }
    }

    /// Updates the open session's activation if it differs from `next` and notifies Core.
    pub(super) fn set_activation(&mut self, next: Activation) {
        if next == Activation::Unfocused {
            self.cancel_foreground_helper(true);
        }
        let changed = self.session.as_mut().is_some_and(|s| {
            let diff = s.activation != next;
            s.activation = next;
            s.markup.enable_labels(next == Activation::Focused);
            diff
        });
        if changed {
            self.notify_activation(next);
        }
    }

    /// Downgrades an open session to [`Activation::Unfocused`]: cancels pending foreground
    /// helper retries, keeps `WS_EX_NOACTIVATE` consistent, arms [`cursor_trap::CursorTrap`]
    /// and `RIDEV_INPUTSINK` raw input, and notifies Core to sync key routing. Never mutates
    /// `shown_over` so an unknown (`0`) or revoked binding can never adopt a window later.
    /// Discards any buffered game pointer press unless preserved explicitly for a clean final
    /// `Show` refusal via [`State::fallback_to_unfocused_keeping_pointer`].
    pub(super) fn fallback_to_unfocused(&mut self) {
        self.pending_game_pointer = None;
        self.fallback_to_unfocused_keeping_pointer();
    }

    pub(super) fn fallback_to_unfocused_keeping_pointer(&mut self) {
        self.cancel_foreground_helper(true);
        // Release any active slow-pointer ClipCursor before switching raw input away from
        // foreground-only mode.
        self.suspend_slow();
        self.set_windows_no_activate(true);
        if let Some(s) = self.session.as_mut() {
            s.had_focus = false;
            if s.cursor_trap.is_none() {
                s.cursor_trap = Some(cursor_trap::CursorTrap::default());
            }
        }
        self.start_cursor_trap_raw_input();
        self.set_activation(Activation::Unfocused);
        // Already unfocused (a shell surface's wait) notifies nothing: the hook all the same.
        self.sync_wheel_sink();
    }

    /// Registers background raw mouse input (`RIDEV_INPUTSINK`) on the bar/primary overlay
    /// window so [`cursor_trap::CursorTrap::on_raw_delta`] observes real mouse motion even
    /// while a foreground game holds focus and pins the cursor.
    pub(super) fn start_cursor_trap_raw_input(&mut self) {
        let target = self
            .session
            .as_ref()
            .and_then(|s| self.windows.get(s.bar_window))
            .or_else(|| self.windows.first())
            .map(|w| w.hwnd);
        if let Some(hwnd) = target {
            #[cfg(test)]
            {
                self.raw_input_requested = slow_pointer::RawMode::InputSink(hwnd.0 as isize);
            }
            if !self.test_mode {
                self.raw_input.register_input_sink(hwnd);
            }
        }
    }

    /// Handles `WM_INPUT`: feeds the cursor-trap detector while `RIDEV_INPUTSINK` is active
    /// (skipping monitor-edge stops so dragging into a screen border never false-triggers),
    /// otherwise hands the report to the slow pointer.
    pub(super) fn on_raw_input_message(&mut self, lp: LPARAM) {
        if self.raw_input.input_sink() {
            let Some(m) = slow_pointer::read_raw(lp) else {
                return;
            };
            if m.absolute || (m.dx == 0 && m.dy == 0) {
                return;
            }
            let Some(pos) = (self.pointer_now)() else {
                return;
            };
            let ahead = Point {
                x: pos.x + m.dx.signum(),
                y: pos.y + m.dy.signum(),
            };
            if self.layout.monitor_at(ahead).is_none() {
                return;
            }
            self.on_cursor_trap_raw_delta(m.dx, m.dy, pos, Instant::now());
        } else {
            self.on_raw_input(lp);
        }
    }

    /// Feeds a relative raw mouse report into the unfocused cursor-trap detector and
    /// promotes the overlay to focused if a foreground game is pinning the pointer.
    pub(super) fn on_cursor_trap_raw_delta(&mut self, dx: i32, dy: i32, pos: Point, now: Instant) {
        let triggered = self
            .session
            .as_mut()
            .filter(|s| s.activation == Activation::Unfocused)
            .and_then(|s| s.cursor_trap.as_mut())
            .is_some_and(|trap| trap.on_raw_delta(dx, dy, pos, now));
        if triggered {
            self.trap_broken();
        }
    }

    /// A foreground game's cursor trap was found: the paces forget the moves of the trap
    /// (the first real move after starts afresh), then the overlay takes the focus
    /// ([`State::promote_to_focused`]).
    pub(super) fn trap_broken(&mut self) {
        if let Some(s) = &mut self.session {
            s.zones.forget_pace();
            s.loupe_pace.forget();
        }
        self.promote_to_focused();
    }

    /// A tick of the shell surface's dismissal (see the `shell` module). The first one
    /// looks whether the overlay, refused the foreground, opened under a shell surface;
    /// if so, the overlay takes its keys from the hook meanwhile, and each tick does what
    /// [`dismiss_step`] says until the overlay is in front or the time is up.
    pub(super) fn on_shell_timer(&mut self, hwnd: HWND) {
        let stop = || {
            // SAFETY: our own window's timer.
            let _ = unsafe { KillTimer(Some(hwnd), SHELL_TIMER) };
        };
        let foreground = (self.foreground)();
        let ours = self.windows.iter().any(|w| w.hwnd.0 as isize == foreground);
        let Some(s) = self.session.as_mut() else {
            stop();
            return;
        };
        let now = Instant::now();
        let mut notify_activation: Option<Activation> = None;
        let mut pending_surface = false;
        let mut d = match s.shell {
            ShellCheck::Idle => {
                if let Some(hold) = &s.shell_anim {
                    if hold.ready_to_release(now) {
                        s.shell_anim = None;
                        stop();
                    } else if let Some(ms) = hold.remaining_ms(now) {
                        // SAFETY: our own window; no callback, so WM_TIMER is posted to it.
                        if unsafe { SetTimer(Some(hwnd), SHELL_TIMER, ms, None) } == 0 {
                            s.shell_anim = None;
                            stop();
                        }
                    } else {
                        s.shell_anim = None;
                        stop();
                    }
                } else {
                    stop();
                }
                return;
            }
            ShellCheck::Pending { target } => {
                let surface = (!ours)
                    .then(|| snip_win::shell_surface_of(foreground))
                    .flatten();
                let Some(surface) = surface else {
                    let was_hidden = s.windows_hidden;
                    s.shell = ShellCheck::Idle;
                    s.shell_anim = None;
                    stop();
                    if was_hidden {
                        self.reveal_deferred_windows();
                        if !ours && !self.test_mode {
                            if let Some(fs_hwnd) = (self.full_screen_check)()
                                .filter(|&h| h != 0 && !self.is_app_hwnd(h))
                            {
                                self.adopt_game_window(fs_hwnd);
                                self.fallback_to_unfocused();
                                self.begin_shell_entrance(now);
                                return;
                            }
                            if snip_win::try_foreground(target).ours
                                && self.confirm_foreground_ownership(None)
                            {
                                if let Some(s) = self.session.as_mut()
                                    && s.activation != Activation::Focused
                                {
                                    s.activation = Activation::Focused;
                                    s.markup.enable_labels(true);
                                    notify_activation = Some(Activation::Focused);
                                }
                                self.begin_shell_entrance(now);
                                if let Some(activation) = notify_activation {
                                    self.notify_activation(activation);
                                }
                                return;
                            }
                        }
                    }
                    self.begin_shell_entrance(now);
                    if !ours {
                        // Refused the foreground over a non-shell window (e.g. an elevated
                        // app, or a launcher such as Raycast, whose UIAccess helper ranks
                        // above snip): hand keys to the hook right away instead of waiting
                        // for the next WATCH_TIMER tick. Such a launcher hides itself as the
                        // overlay shows and Windows hands the foreground to the window
                        // below, no switch of the user's: as after a shell surface, the
                        // handover's grace takes the foreground back instead of closing.
                        if let Some(s) = self.session.as_mut() {
                            s.handover = Some(Handover { target, since: now });
                        }
                        self.focus_moved(foreground, true);
                    }
                    return;
                };
                if !s.windows_hidden && s.shell_anim.is_none() {
                    s.shell_anim = snip_win::suppress_client_area_animation()
                        .map(ShellAnimHold::while_dismissing);
                }
                info!(
                    surface = surface.name(),
                    anim_suppressed = s.shell_anim.is_some(),
                    windows_hidden = s.windows_hidden,
                    "overlay: opened under a shell surface; dismissing it"
                );
                // Its keys come from the hook until it is in front ([`watch_step`]'s
                // KeysFromHook, at once).
                if s.activation != Activation::Unfocused {
                    s.activation = Activation::Unfocused;
                    s.markup.enable_labels(false);
                    notify_activation = Some(Activation::Unfocused);
                }
                s.shown_over = foreground;
                pending_surface = true;
                ShellDismiss {
                    surface,
                    target,
                    started: now,
                    escapes: 0,
                    last_escape: None,
                    focus_tries: 0,
                    last_try: None,
                    gone: None,
                }
            }
            ShellCheck::Running(d) => d,
        };
        let windows_hidden = s.windows_hidden;
        let shell = pending_surface
            || (!ours && foreground != 0 && snip_win::shell_surface_of(foreground).is_some());
        if !shell && d.gone.is_none() {
            d.gone = Some(now);
        }
        let view = DismissView {
            elapsed: now.saturating_duration_since(d.started),
            since_escape: d.last_escape.map(|t| now.saturating_duration_since(t)),
            escapes: d.escapes,
            focus_tries: d.focus_tries,
            since_gone: d.gone.map(|t| now.saturating_duration_since(t)),
            ours,
            shell,
            none: foreground == 0,
            modifiers: snip_win::shortcut_modifiers_held(),
        };
        let mut step = dismiss_step(view);
        if windows_hidden && step == DismissStep::TakeForeground && shell && view.modifiers {
            // Keep overlay windows hidden while shortcut modifiers are still held over the
            // shell surface; trying to focus a hidden window cannot succeed anyway.
            step = DismissStep::Wait;
        }
        match step {
            DismissStep::Wait | DismissStep::Done | DismissStep::GiveUp => {}
            DismissStep::TakeForeground => {
                if shell
                    && let Some(s) = self.session.as_mut()
                    && s.shell_anim.is_none()
                {
                    s.shell_anim = snip_win::suppress_client_area_animation()
                        .map(ShellAnimHold::while_dismissing);
                }
                if windows_hidden {
                    self.reveal_deferred_windows();
                }
                if let Some(fs_hwnd) =
                    (self.full_screen_check)().filter(|&h| h != 0 && !self.is_app_hwnd(h))
                {
                    self.adopt_game_window(fs_hwnd);
                    if let Some(s) = self.session.as_mut() {
                        // Start/shell closed back to a full-screen game: update `shown_over`
                        // and restore policy from the dismissed shell surface to the game,
                        // finish dismissal at once, stop the 10 ms timer, and start the
                        // entrance with hook keys.
                        s.shell = ShellCheck::Idle;
                        s.shell_anim = None;
                        s.handover = None;
                    }
                    stop();
                    self.fallback_to_unfocused();
                    self.begin_shell_entrance(now);
                    info!(
                        surface = d.surface.name(),
                        at_ms = snip_capture::ms(now.saturating_duration_since(d.started)),
                        "overlay: shell surface dismissed back to a full-screen game; keeping hook keys"
                    );
                    return;
                }
                let t = snip_win::try_foreground(d.target);
                d.focus_tries += 1;
                d.last_try = Some(t);
                if t.ours {
                    step = DismissStep::Done;
                }
            }
            DismissStep::SendEscape => {
                if let Some(s) = self.session.as_mut()
                    && s.shell_anim.is_none()
                {
                    s.shell_anim = snip_win::suppress_client_area_animation()
                        .map(ShellAnimHold::while_dismissing);
                }
                if windows_hidden {
                    self.reveal_deferred_windows();
                }
                let after = snip_win::send_escape_to_shell(foreground);
                let sent = after.is_some();
                if sent {
                    d.escapes += 1;
                }
                if after.is_some_and(|a| a != foreground) {
                    // The foreground changed as the key went: it may have reached that
                    // window instead of the shell surface.
                    warn!(
                        "overlay: the foreground changed as the Esc for the shell surface was sent"
                    );
                }
                d.last_escape = Some(now);
                info!(
                    sent,
                    escapes = d.escapes,
                    at_ms = snip_capture::ms(now.saturating_duration_since(d.started)),
                    "overlay: Esc sent to the shell surface"
                );
            }
        }
        let ms = |t: Option<Instant>| {
            t.map(|t| snip_capture::ms(t.saturating_duration_since(d.started)))
        };
        let last = d.last_try;
        let shell_confirmed_focus =
            step == DismissStep::Done && self.confirm_foreground_ownership(None);
        let foreground_is_app = foreground != 0 && self.is_app_hwnd(foreground);
        if let Some(s) = self.session.as_mut() {
            match step {
                DismissStep::Done => {
                    if shell_confirmed_focus {
                        if s.activation != Activation::Focused {
                            s.activation = Activation::Focused;
                            s.markup.enable_labels(true);
                            notify_activation = Some(Activation::Focused);
                        }
                        s.cursor_trap = None;
                    }
                    s.shell = ShellCheck::Idle;
                    s.handover = Some(Handover {
                        target: d.target,
                        since: now,
                    });
                    if let Some(hold) = s.shell_anim.as_mut() {
                        hold.settle_from(now);
                        let ms = hold.remaining_ms(now).unwrap_or(1);
                        // SAFETY: our own window; no callback, so WM_TIMER is posted to it.
                        if unsafe { SetTimer(Some(hwnd), SHELL_TIMER, ms, None) } == 0 {
                            s.shell_anim = None;
                            stop();
                        }
                    } else {
                        stop();
                    }
                    info!(
                        surface = d.surface.name(),
                        escapes = d.escapes,
                        focus_tries = d.focus_tries,
                        gone_ms = ms(d.gone),
                        in_front_ms = ms(Some(now)),
                        "overlay: the shell surface went; the overlay is in front with its keys"
                    );
                }
                DismissStep::GiveUp => {
                    // Stays over whatever is in front now, its keys from the hook, as before.
                    if foreground != 0 && !foreground_is_app {
                        s.shown_over = foreground;
                    }
                    s.shell = ShellCheck::Idle;
                    s.shell_anim = None;
                    stop();
                    info!(
                        surface = d.surface.name(),
                        still_shell = shell,
                        escapes = d.escapes,
                        focus_tries = d.focus_tries,
                        attach_tried = last.map(|t| t.attach_tried),
                        attached = last.map(|t| t.attached),
                        set_foreground = last.map(|t| t.set),
                        gone_ms = ms(d.gone),
                        "overlay: the shell surface was not dismissed; its keys stay with the hook"
                    );
                }
                DismissStep::Wait | DismissStep::TakeForeground | DismissStep::SendEscape => {
                    if d.focus_tries == 1
                        && step == DismissStep::TakeForeground
                        && let Some(t) = last
                    {
                        info!(
                            attach_tried = t.attach_tried,
                            attached = t.attached,
                            set_foreground = t.set,
                            shell,
                            "overlay: taking the foreground under the shell surface failed"
                        );
                    }
                    s.shell = ShellCheck::Running(d);
                }
            }
        }
        if matches!(step, DismissStep::Done | DismissStep::GiveUp) {
            self.reveal_deferred_windows();
            self.begin_shell_entrance(now);
        }
        if let Some(activation) = notify_activation {
            self.notify_activation(activation);
        }
    }

    /// Shows overlay windows that were kept hidden while shortcut modifiers were held over a
    /// shell surface. Kept minimal so an immediate `Esc` goes right after `SetWindowPos`,
    /// with the frozen picture already in place behind the shell surface.
    fn reveal_deferred_windows(&mut self) {
        let Some(s) = self.session.as_mut() else {
            return;
        };
        if !s.windows_hidden {
            return;
        }
        s.windows_hidden = false;
        let times = s.deferred_times.take();
        let reveal = Instant::now();
        let mut show_error = None;
        if !self.test_mode {
            for w in &mut self.windows {
                set_ex_style(w.hwnd, false, false);
                let b = w.monitor.bounds;
                // SAFETY: our own window; shown without activating so Esc reaches the shell
                // surface immediately after.
                if let Err(e) = unsafe {
                    SetWindowPos(
                        w.hwnd,
                        Some(HWND_TOPMOST),
                        b.left,
                        b.top,
                        b.right - b.left,
                        b.bottom - b.top,
                        SWP_SHOWWINDOW | SWP_NOACTIVATE,
                    )
                } {
                    show_error = Some(e.code().0);
                }
            }
        }
        let paint_failed = self.windows.iter().any(|w| !w.picture_shown) && self.paint().is_err();
        if show_error.is_some() || paint_failed {
            tracing::warn!(show_error, paint_failed, "overlay: deferred reveal failed");
        } else if let Some((trigger, waiting)) = times {
            info!(
                modifier_wait_ms = snip_capture::ms(reveal.saturating_duration_since(waiting)),
                reveal_ms = snip_capture::ms(reveal.saturating_duration_since(trigger)),
                submit_ms = snip_capture::ms(trigger.elapsed()),
                "overlay: deferred reveal"
            );
        }
    }

    /// Starts the overlay's entrance once a shell surface has gone (or dismissal ended),
    /// unveiling the capture bar and dimming the whole screen together so the frozen shell
    /// surface never shows as a bright cutout that pops dark.
    pub(super) fn begin_shell_entrance(&mut self, now: Instant) {
        let mut snap_dim = false;
        let mut run_post_show = false;
        {
            let Some(s) = self.session.as_mut() else {
                return;
            };
            if s.post_show_pending {
                s.post_show_pending = false;
                run_post_show = true;
            }
            if s.stage != Stage::Before {
                if !run_post_show {
                    return;
                }
            } else {
                snap_dim = s.start_entrance(now);
            }
        }
        if snap_dim {
            for w in &mut self.windows {
                if w.stack.set_dim(1.0).is_ok() {
                    w.commit_pending = true;
                }
            }
        }
        self.redraw();
        if run_post_show {
            // Release any cursor clip only through the single confirmed-ownership
            // path AFTER `self.redraw()`.
            if self.session.as_ref().is_some_and(|s| s.had_focus) {
                let _ = self.confirm_foreground_ownership(None);
            }
            let shape = self.set_cursor();
            self.shown_pointer = Some(shape);
            self.schedule_prepare_bars();
            if let Some(s) = &self.session {
                if s.activation == Activation::Focused {
                    self.start_slow_pointer();
                } else if s.cursor_trap.is_none() {
                    // A game fallback already armed the trap. A deferred timeout hasn't.
                    self.fallback_to_unfocused();
                }
            }
            self.scan_hidden();
            self.boost_clock();
        }
    }
}

/// What the watch timer does with the open overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WatchStep {
    Stay,
    /// The overlay is not in front: its keys come from the keyboard hook from now on, as
    /// for an overlay opened without the focus.
    KeysFromHook,
    Close(CloseReason),
    /// The focus went to another program: the overlay cancels as Esc does.
    FocusLeft,
    /// The focus went elsewhere while the shell hands the foreground back after a shell
    /// surface's dismissal ([`shell::Handover`]): the overlay takes the foreground back, or,
    /// refused it, takes its keys from the hook over what is in front.
    Retake,
}

/// What the watch timer does, from the foreground window now (`foreground`, 0 for none;
/// `ours` when it is one of the overlay's windows, `app` when it is any of snip's). No
/// foreground window (a switch under way) or one of the overlay's changes nothing.
///
/// - Opened without the focus over `shown_over`: when another window is in front, the
///   overlay closes. The user switched away (Alt+Tab, the Win key, a click on the taskbar);
///   the overlay may now be hidden, and the hook would keep its keys from that window.
/// - During the shell's handover after a shell surface's dismissal (`handover`, see
///   [`shell::HANDOVER_GRACE`]), a focus loss that would close or cancel it takes the
///   foreground back instead ([`WatchStep::Retake`]).
/// - Focused, but never had the focus (`had_focus` false: Windows refused it, or the
///   program took it back), or lost it to a full-screen program (`full_screen`, only asked
///   then): its key messages go to that program, so the keys come from the hook instead.
///   Lost to another of snip's windows (a flyout, the toast, the corner card, an editor) it
///   stays; lost to any other program (Alt+Tab, the Win key, the taskbar) it cancels as Esc
///   does, as Snipping Tool's.
#[allow(clippy::too_many_arguments, reason = "everything the watch looks at")]
pub(super) fn watch_step(
    activation: Activation,
    had_focus: bool,
    shown_over: isize,
    foreground: isize,
    ours: bool,
    app: bool,
    handover: bool,
    full_screen: impl FnOnce() -> Option<isize>,
) -> WatchStep {
    if foreground == 0 || ours {
        return WatchStep::Stay;
    }
    let step = match activation {
        Activation::Unfocused if foreground == shown_over => WatchStep::Stay,
        Activation::Unfocused => WatchStep::Close(CloseReason::ForegroundChanged),
        Activation::Focused if !had_focus => WatchStep::KeysFromHook,
        Activation::Focused if app => WatchStep::Stay,
        Activation::Focused if full_screen().is_some_and(|h| h == foreground) => {
            WatchStep::KeysFromHook
        }
        Activation::Focused => WatchStep::FocusLeft,
    };
    // Brought in front past a shell surface, the overlay loses the foreground as the shell
    // hands it back to the program that had it before: not the user switching away.
    match step {
        WatchStep::FocusLeft | WatchStep::Close(CloseReason::ForegroundChanged) if handover => {
            WatchStep::Retake
        }
        step => step,
    }
}
