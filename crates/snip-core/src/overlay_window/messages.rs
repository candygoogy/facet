//! The window procedure and the message table.

use super::*;

/// Whether handling `msg` may change what UI Automation sees of the overlay (its bars,
/// the focus, the selection), so the provider's model syncs after it. Not after a
/// `WM_GETOBJECT` (it syncs as it answers), nor after high-frequency or paint messages that
/// never rebuild the element tree (`WM_INPUT`, `WM_SETCURSOR`, `WM_MOUSEMOVE`, `WM_TIMER`,
/// `WM_PAINT`, `WM_NCHITTEST`). Drag-size notifications and Window-mode highlight focus on
/// `WM_MOUSEMOVE` run through [`State::sync_uia_move`] without rebuilding the tree per packet.
fn uia_may_change(msg: u32) -> bool {
    !matches!(
        msg,
        WM_GETOBJECT
            | WM_INPUT
            | WM_SETCURSOR
            | WM_MOUSEMOVE
            | WM_OVERLAY_FED_MOVE
            | WM_TIMER
            | WM_PAINT
            | WM_NCHITTEST
    )
}

pub(super) unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    // Timed while an entrance is watched ([`crate::turn_watch`]), `DefWindowProcW` included.
    let entered = crate::turn_watch::proc_enters();
    // SAFETY: as in `handle_window_message`, which this only times.
    let result = unsafe { handle_window_message(hwnd, msg, wp, lp) };
    crate::turn_watch::proc_leaves(entered, msg, wp.0);
    result
}

/// [`window_proc`]'s work.
///
/// # Safety
///
/// Called only by the overlay's window procedure, on the thread that owns `hwnd`.
unsafe fn handle_window_message(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(lp) = crate::ime::focus(hwnd, msg, wp, lp) else {
        return LRESULT(0);
    };
    // SAFETY: GWLP_USERDATA is 0 or the pointer `Overlay` stored: its `RefCell<State>`, which
    // outlives the window (the pointer is cleared and the window destroyed before the state
    // is freed). All of this runs on the thread that owns the window and the state.
    unsafe {
        // The client area is the whole window (the caption and the frame of
        // [`OVERLAY_STYLE`] taken away). Answered before anything else: the first one comes
        // while the window is being made.
        if let Some(r) = snip_win::hidden_caption(msg) {
            return r;
        }
        // Shown without the focus (WS_EX_NOACTIVATE, set by `show`): a click must not
        // activate the window, also while the state is busy.
        if msg == WM_MOUSEACTIVATE
            && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_NOACTIVATE.0 as isize != 0
        {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<State>;
        if let Some(cell) = ptr.as_ref()
            && let Ok(mut state) = cell.try_borrow_mut()
        {
            let result = state.handle(hwnd, msg, wp, lp);
            if let Some(s) = &state.session {
                crate::ime::sync(hwnd, &s.markup, msg, wp, || {
                    let origin = state
                        .windows
                        .iter()
                        .find(|w| w.hwnd == hwnd)
                        .map(|w| w.monitor.bounds)
                        .unwrap_or_default();
                    snip_render::ViewTransform {
                        scale: 1.,
                        offset: PointF {
                            x: -(origin.left as f32),
                            y: -(origin.top as f32),
                        },
                    }
                });
            }
            if let Some(result) = result {
                return result;
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

impl State {
    /// A message to one of the windows; then the slow pointer starts or ends as the
    /// overlay now is.
    pub(super) fn handle(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> Option<LRESULT> {
        #[cfg(feature = "test-hooks")]
        if msg == snip_win::overlay_probe::MESSAGE {
            return Some(LRESULT(self.probe(wp.0, lp.0) as isize));
        }
        if !matches!(msg, WM_SETCURSOR | WM_MOUSEMOVE) {
            self.cursor_fresh.set(false);
        }
        let result = self.handle_message(hwnd, msg, wp, lp);
        if !matches!(msg, WM_INPUT | WM_SETCURSOR | WM_NCHITTEST | WM_PAINT) {
            self.update_slow_pointer();
        }
        // Narrator, once a client asked: a release or a key's end says the size held back.
        if self.uia.served() {
            if uia_may_change(msg) {
                self.sync_uia(matches!(msg, WM_LBUTTONUP | WM_KEYUP | WM_SYSKEYUP));
            } else if msg == WM_MOUSEMOVE {
                self.sync_uia_move();
            }
        }
        result
    }

    pub(super) fn handle_message(
        &mut self,
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> Option<LRESULT> {
        if let Some(s) = &mut self.session
            && let Some(effect) = crate::ime::message(hwnd, &mut s.markup, msg, wp, lp)
        {
            self.drawn(effect, false);
            return Some(LRESULT(0));
        }
        match msg {
            WM_ERASEBKGND => return Some(LRESULT(1)),
            WM_GETOBJECT => return self.uia_object(hwnd, wp, lp),
            crate::uia::WM_UIA_ACT => {
                if let Some(act) = crate::uia::Act::of(wp.0) {
                    self.cancel_zone_shortcut();
                    self.uia_act(act, lp.0 as i32);
                }
                return Some(LRESULT(0));
            }
            // First: while slow, the pointer moves only as this is handled; while unfocused,
            // raw deltas detect a foreground game pinning the cursor. Windows answers it too
            // (it cleans up after the input).
            WM_INPUT => {
                self.on_raw_input_message(lp);
                return None;
            }
            // The slow pointer lets go for good in this Ctrl hold: the focus went, a mode
            // was cancelled (a dialog, a system menu), or the monitors' scale changed.
            WM_KILLFOCUS | WM_DPICHANGED => {
                self.cancel_zone_shortcut();
                if msg == WM_DPICHANGED {
                    snip_win::invalidate_monitors_cache();
                }
                self.suspend_slow();
                self.hide_key_tips();
                return None;
            }
            WM_CANCELMODE => {
                self.pending_game_pointer = None;
                self.cancel_zone_shortcut();
                self.suspend_slow();
                self.hide_key_tips();
                if self.session.as_ref().is_some_and(|s| s.press.is_some()) {
                    let at = self.lost_release_point();
                    self.on_lost_release(at);
                }
                return None;
            }
            WM_CAPTURECHANGED => {
                // Capture moved away from this window while a press/drag was active: end it
                // cleanly so the drag or button visual never sticks. Normal WM_LBUTTONUP
                // clears `s.press` before calling ReleaseCapture, so this is a no-op there.
                if lp.0 != hwnd.0 as isize {
                    self.pending_game_pointer = None;
                    if self.session.as_ref().is_some_and(|s| s.press.is_some()) {
                        let at = self.lost_release_point();
                        self.on_lost_release(at);
                    }
                }
                return None;
            }
            WM_CLOSE => {
                self.cancel_by(Cancel::WmClose);
                return Some(LRESULT(0));
            }
            WM_PAINT => {
                // SAFETY: our own window.
                unsafe {
                    let _ = ValidateRect(Some(hwnd), None);
                }
                self.redraw();
                return Some(LRESULT(0));
            }
            WM_SETTINGCHANGE
            | WM_SYSCOLORCHANGE
            | WM_DWMCOLORIZATIONCOLORCHANGED
            | WM_THEMECHANGED
            | WM_POWERBROADCAST => {
                self.system_look = None;
                if msg == WM_SETTINGCHANGE && self.session.is_some() {
                    let on = self
                        .animations_override
                        .unwrap_or_else(snip_win::animations_enabled);
                    self.refresh_motion(on);
                }
                // A contrast theme turned on, off or changed: the colours this process
                // paints with are read again here, never on the way to a frame.
                let contrast = snip_render::contrast::heard(msg, &mut self.contrast_seen);
                if contrast || matches!(msg, WM_SETTINGCHANGE | WM_THEMECHANGED) {
                    self.refresh_theme(snip_win::is_dark_mode(), contrast);
                }
                return None;
            }
            WM_DISPLAYCHANGE => {
                snip_win::invalidate_monitors_cache();
                self.suspend_slow();
                // A new rate, perhaps: the drags' refreshes are measured against it afresh.
                for w in &mut self.windows {
                    w.vblank.forget_rate();
                    w.refresh_hz = None;
                }
                self.cancel(CloseReason::DisplayChanged);
                return None;
            }
            // The overlay lost the activation (WA_INACTIVE), or the focus went to another
            // thread's window: gone to another program, the overlay cancels at once
            // Windows answers the rest.
            WM_ACTIVATE if wp.0 & 0xffff == WA_INACTIVE as usize => {
                self.suspend_slow();
                self.focus_moved((self.foreground)(), false);
                return None;
            }
            WM_ACTIVATEAPP if wp.0 == 0 => {
                self.suspend_slow();
                self.focus_moved((self.foreground)(), false);
                return None;
            }
            // Activated: Ctrl may have been let go while the overlay had no key messages.
            WM_ACTIVATE => {
                // Before `DefWindowProcW` gives the focus (1.5 to 6.7 ms in real use).
                self.entrance_pointer_first();
                self.mouse_ctrl = (self.ctrl_now)();
                self.sync_ctrl();
                return None;
            }
            WM_TIMER if wp.0 == WATCH_TIMER => {
                self.watch();
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == SHELL_TIMER => {
                self.on_shell_timer(hwnd);
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == FADE_TIMER => {
                self.on_fade_timer();
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == TOOLTIP_TIMER => {
                self.show_tip();
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == HINT_TIMER => {
                self.expire_hint(Instant::now());
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == LOUPE_TIMER => {
                self.on_loupe_timer(Instant::now());
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == zones::PANEL_TIMER => {
                // SAFETY: single shot on our own overlay window.
                let _ = unsafe { KillTimer(Some(hwnd), zones::PANEL_TIMER) };
                self.poll_panels();
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0 == EXTRACT_TIMER => {
                self.on_extract_timer();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_CLEAN => {
                self.take_clean();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_HIDDEN => {
                self.take_hidden();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_BANNER => {
                self.take_banner();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_FED_DOWN => {
                self.on_fed_down(hwnd, snip_win::unpack_point(lp.0));
                return Some(LRESULT(0));
            }
            WM_OVERLAY_FED_UP => {
                self.on_fed_up(snip_win::unpack_point(lp.0));
                return Some(LRESULT(0));
            }
            WM_OVERLAY_FED_MOVE => {
                self.on_fed_move();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_PREPARE_BARS => {
                self.entrance_pointer_first();
                self.log_shown_pointer();
                if self.session.is_some() {
                    if let Err(e) = self.prepare_bars() {
                        info!("overlay: preparing the bars failed: {e}");
                    }
                    self.ensure_magnetic_rects();
                    self.begin_zones();
                }
                return Some(LRESULT(0));
            }
            WM_OVERLAY_ZONES => {
                let Some(s) = &self.session else {
                    return Some(LRESULT(0));
                };
                if s.session_id as usize != wp.0 {
                    return Some(LRESULT(0));
                }
                if matches!(s.magnetic.pixels, MagneticPixels::Reading(_)) {
                    // SAFETY: this is our own timer. take_zones re-arms it if
                    // the GPU or copy is still pending, including a failed post.
                    let _ = unsafe { KillTimer(Some(hwnd), zones::PANEL_TIMER) };
                }
                self.entrance_pointer_first();
                self.take_zones();
                return Some(LRESULT(0));
            }
            hug::WM_OVERLAY_HUGGED => {
                self.take_hug();
                return Some(LRESULT(0));
            }
            WM_OVERLAY_FOREGROUND => {
                self.on_foreground_done(wp.0, lp.0 != 0);
                return Some(LRESULT(0));
            }
            WM_OVERLAY_RESTORE_DONE => {
                self.on_restore_done(wp.0, lp.0 != 0);
                return Some(LRESULT(0));
            }
            _ => {}
        }
        self.session.as_ref()?;
        let origin = self.windows.iter().find(|w| w.hwnd == hwnd)?.monitor.bounds;
        let at = |lp: LPARAM| {
            let c = client_point(lp);
            Point {
                x: c.x + origin.left,
                y: c.y + origin.top,
            }
        };
        if matches!(msg, WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP) {
            self.mouse_shift = wp.0 & MK_SHIFT != 0;
        }
        if matches!(
            msg,
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
        ) && self
            .session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Unfocused)
        {
            log_unfocused_button(hwnd, msg);
        }
        // The user acts in the overlay: a focus loss from now on is theirs.
        if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN)
            && let Some(s) = self.session.as_mut()
        {
            s.handover = None;
        }
        match msg {
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                if self.set_cursor().is_some() {
                    self.cursor_fresh.set(true);
                }
                Some(LRESULT(1))
            }
            WM_MOUSEMOVE => {
                let ctrl = wp.0 & MK_CONTROL.0 as usize != 0;
                // A press taken from the notification banner is down though Windows says not.
                let held = wp.0 & MK_LBUTTON != 0 || self.fed_pressing();
                self.on_move_with_ctrl(at(lp), held, Some(ctrl));
                self.cursor_fresh.set(false);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                // SAFETY: our own window, on its thread.
                unsafe { SetCapture(hwnd) };
                self.on_down(at(lp));
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                // The press ends before the capture: ReleaseCapture sends WM_CAPTURECHANGED.
                self.on_up(at(lp));
                // SAFETY: plain call; releasing a capture we do not hold does nothing.
                unsafe {
                    let _ = ReleaseCapture();
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONDOWN => {
                self.on_right_down(at(lp));
                Some(LRESULT(0))
            }
            WM_MBUTTONDOWN => {
                self.on_middle_down(at(lp));
                Some(LRESULT(0))
            }
            // Swallowed: left to DefWindowProc, it would send WM_CONTEXTMENU.
            WM_RBUTTONUP => Some(LRESULT(0)),
            WM_CHAR
                if self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.markup.editing_label() || s.markup.format_field()) =>
            {
                if let Some(s) = &mut self.session {
                    let effect = s.markup.label_char(wp.0 as u16);
                    self.drawn(effect, false);
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = wp.0 as u16;
                // Bit 30 also covers a letter already down when the overlay opened.
                let repeat = lp.0 & (1 << 30) != 0;
                let ctrl = key_down(VK_CONTROL.0);
                // Alt with Ctrl arrives as WM_KEYDOWN too.
                let alt = msg == WM_SYSKEYDOWN || (ctrl && key_down(VK_MENU.0));
                if is_ctrl(vk) {
                    if !repeat {
                        self.on_ctrl(true);
                    }
                } else if self.image_key(vk)
                    && (repeat || alt || key_down(VK_LWIN.0) || key_down(VK_RWIN.0))
                {
                    self.cancel_zone_shortcut();
                }
                let typing = self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.markup.editing_label() || s.markup.format_field());
                if is_alt(vk) && !typing {
                    self.on_alt_down(repeat);
                }
                // One press, one action: held on a menu row, Enter must not go on to copy
                // what the row selected. Let system Space cancel a fresh Alt tap.
                let action = vk == VK_RETURN.0 || (vk == VK_SPACE.0 && (!alt || ctrl));
                if repeat && !typing && action {
                    return Some(LRESULT(0));
                }
                let mods = Mods {
                    ctrl,
                    shift: key_down(VK_SHIFT.0),
                    alt,
                };
                self.on_key(vk, mods).then_some(LRESULT(0))
            }
            // Only Ctrl's release matters (the lens while selecting); Windows answers it.
            // And Alt's: alone, it shows or hides the access keys' tips; answered then, so
            // Windows enters no menu mode.
            WM_KEYUP | WM_SYSKEYUP => {
                if is_ctrl(wp.0 as u16) {
                    self.on_ctrl(false);
                } else if is_shift(wp.0 as u16) {
                    self.cancel_zone_shortcut();
                }
                (is_alt(wp.0 as u16) && self.on_alt_up()).then_some(LRESULT(0))
            }
            // Alt+letter's character: the overlay has no menu to look it up in, so Windows
            // would only beep.
            WM_SYSCHAR => Some(LRESULT(0)),
            // Ctrl+wheel zooms the lens while it shows; the wheel alone steps a lit zone one
            // level larger or smaller.
            WM_MOUSEWHEEL => {
                let ctrl = wp.0 & MK_CONTROL.0 as usize != 0;
                self.on_wheel(snip_win::wheel_delta(wp.0), ctrl)
                    .then_some(LRESULT(0))
            }
            // The wheel taken from the program in front while open without the focus: as
            // `WM_MOUSEWHEEL`, Ctrl read now (no key messages come). Always answered: it
            // was swallowed for the overlay, so it goes nowhere else.
            WM_OVERLAY_WHEEL => {
                let ctrl = (self.ctrl_now)();
                self.on_wheel(snip_win::wheel_delta(wp.0), ctrl);
                Some(LRESULT(0))
            }
            WM_OVERLAY_HWHEEL | WM_MOUSEHWHEEL => {
                let ctrl = (msg == WM_MOUSEHWHEEL).then_some(wp.0 & MK_CONTROL.0 as usize != 0);
                if self.clear_zone_for_pointer(ctrl) {
                    self.redraw();
                }
                (msg == WM_OVERLAY_HWHEEL).then_some(LRESULT(0))
            }
            _ => None,
        }
    }
}
