//! Keys, pointer, buttons and flyouts.

use super::*;

/// What a key or a button of the clip window asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipAction {
    /// Play or pause (Space, Play).
    PlayPause,
    /// One frame back (Left).
    StepBack,
    /// One frame on (Right).
    StepForward,
    /// Mute or unmute (M, Mute).
    Mute,
    /// Open or close the volume flyout (Volume).
    Volume,
    /// Trim mode (Ctrl+E, Trim).
    Trim,
    /// Trim mode's Apply (Enter): the kept part into a new file beside the original.
    TrimApply,
    /// Trim mode's Cancel (Esc): out of trim mode, a running trim stopped.
    TrimCancel,
    /// The GIF panel (Ctrl+G, Create GIF).
    Gif,
    /// The file on the clipboard (Ctrl+C, Copy).
    Copy,
    /// Save as (Ctrl+S, Save as).
    SaveAs,
    /// Hand the finished clip to Windows Share.
    Share,
    /// Explorer on the file (the folder button).
    OpenFolder,
    /// The file to the Recycle Bin and the window closed (the Delete key, Delete).
    Delete,
}

/// The action of key `vk` with Ctrl down or not. A key held down (`repeat`, Windows'
/// auto-repeat) steps frame after frame and does nothing else again.
pub(crate) fn clip_key(vk: u16, ctrl: bool, repeat: bool) -> Option<ClipAction> {
    let action = match (vk, ctrl) {
        (v, false) if v == VK_SPACE.0 => ClipAction::PlayPause,
        (v, false) if v == VK_LEFT.0 => ClipAction::StepBack,
        (v, false) if v == VK_RIGHT.0 => ClipAction::StepForward,
        (0x4d, false) => ClipAction::Mute,
        (0x45, true) => ClipAction::Trim,
        (0x47, true) => ClipAction::Gif,
        (0x43, true) => ClipAction::Copy,
        (0x53, true) => ClipAction::SaveAs,
        (v, false) if v == VK_DELETE.0 => ClipAction::Delete,
        _ => return None,
    };
    let steps = matches!(action, ClipAction::StepBack | ClipAction::StepForward);
    (!repeat || steps).then_some(action)
}

/// The control that takes the keyboard focus after `from` with Tab (before it with
/// Shift+Tab, `backwards`): the timeline's (`lead`: its thumb with a clip loaded, the trim
/// handles in trim mode), then the clip bar's enabled buttons from left to right, round
/// again. From no focus, the first (the last backwards).
pub(crate) fn next_clip_focus(
    bar: &Bar,
    lead: &[ControlId],
    from: Option<ControlId>,
    backwards: bool,
) -> Option<ControlId> {
    let order: Vec<ControlId> = lead
        .iter()
        .copied()
        .chain(
            bar.controls
                .iter()
                .filter(|c| c.state != ControlState::Disabled)
                .map(|c| c.id),
        )
        .collect();
    let n = order.len();
    let at = from.and_then(|id| order.iter().position(|o| *o == id));
    let i = match (at, backwards) {
        (None, false) => 0,
        (None, true) => n.checked_sub(1)?,
        (Some(i), false) => (i + 1) % n,
        (Some(i), true) => (i + n - 1) % n,
    };
    order.get(i).copied()
}

/// Whether the window does `a` for its clip: a temporary clip (auto-save off) was never
/// saved, so it has no folder to open and nothing to delete (its copy goes by itself after
/// a day), and the Delete key does nothing for it either.
pub(crate) fn offered(a: ClipAction, temporary: bool) -> bool {
    !(temporary && matches!(a, ClipAction::OpenFolder | ClipAction::Delete))
}

// The clipboard, Save as and Share use precisely the same file the player
// shows. An Explorer view never offers Delete, even via the keyboard.
pub(super) fn file_actions(bar: &mut Bar, external: bool, loaded: bool, ready: bool) {
    if external {
        bar.controls.retain(|c| c.id != ControlId::ClipDelete);
        if let Some(folder) = bar
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::ClipFolder)
        {
            folder.tooltip = "Open folder";
            folder.state = if loaded {
                ControlState::Normal
            } else {
                ControlState::Disabled
            };
            let by = bar.rect.right - folder.rect.right;
            for c in &mut bar.controls {
                if matches!(
                    c.id,
                    ControlId::ClipTrim
                        | ControlId::ClipGif
                        | ControlId::ClipCopy
                        | ControlId::ClipSaveAs
                        | ControlId::ClipShare
                        | ControlId::ClipFolder
                ) {
                    c.rect = c.rect.translate(by, 0);
                }
            }
        }
    }
    if !ready
        && let Some(c) = bar
            .controls
            .iter_mut()
            .find(|c| c.id == ControlId::ClipShare)
    {
        c.state = ControlState::Disabled;
    }
}

/// The action of the clip bar's (or the volume flyout's) button `id`.
pub(crate) fn action_of(id: ControlId) -> Option<ClipAction> {
    Some(match id {
        ControlId::ClipPlay => ClipAction::PlayPause,
        ControlId::ClipMute => ClipAction::Mute,
        ControlId::ClipVolume => ClipAction::Volume,
        ControlId::ClipTrim => ClipAction::Trim,
        ControlId::ClipGif => ClipAction::Gif,
        ControlId::ClipCopy => ClipAction::Copy,
        ControlId::ClipSaveAs => ClipAction::SaveAs,
        ControlId::ClipShare => ClipAction::Share,
        ControlId::ClipFolder => ClipAction::OpenFolder,
        ControlId::ClipDelete => ClipAction::Delete,
        ControlId::TrimApply => ClipAction::TrimApply,
        ControlId::TrimCancel => ClipAction::TrimCancel,
        _ => return None,
    })
}

impl State {
    pub(super) fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let now = Instant::now();
        match msg {
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                // SAFETY: our window; the content is DirectComposition's.
                let _ = unsafe { ValidateRect(Some(self.hwnd), None) };
                Some(LRESULT(0))
            }
            WM_SIZE => {
                self.resized();
                Some(LRESULT(0))
            }
            WM_GETMINMAXINFO => {
                self.min_size(lp);
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                if msg == WM_SETTINGCHANGE {
                    self.animations_changed(snip_win::animations_enabled());
                }
                let contrast = snip_render::contrast::heard(msg, &mut self.contrast_seen);
                if contrast || snip_win::is_theme_change(msg, lp.0) {
                    self.theme_changed();
                }
                None
            }
            WM_MOUSEMOVE => {
                self.mouse_move(client_point(lp), now);
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_leave = false;
                self.pointer = None;
                if self.bar.hover(None) {
                    self.parts.push(self.time_area());
                }
                if let Some(f) = self.flyout.as_mut()
                    && f.bar.hover(None)
                    && let Some(r) = self.flyout_area()
                {
                    self.parts.push(r);
                }
                if self.volume_slider_hover {
                    self.volume_slider_hover = false;
                    self.sync_volume_thumb(now);
                }
                if self.timeline_hover || self.handle_hover.is_some() {
                    self.timeline_hover = false;
                    self.handle_hover = None;
                    self.sync_timeline_motion(now);
                    self.parts.push(self.timeline_area());
                }
                self.gif_mouse_left(now);
                self.delete_ask_mouse_left();
                self.rest_on(None, now);
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                self.left_down(client_point(lp), now);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                self.left_up(client_point(lp), now);
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED => {
                if lp.0 != self.hwnd.0 as isize {
                    self.end_drags(now);
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let vk = (wp.0 & 0xffff) as u16;
                // Bit 30: the key was already down (Windows' auto-repeat).
                let repeat = lp.0 & (1 << 30) != 0;
                // SAFETY: plain calls.
                let (ctrl, shift) = unsafe {
                    (
                        GetKeyState(i32::from(VK_CONTROL.0)) < 0,
                        GetKeyState(i32::from(VK_SHIFT.0)) < 0,
                    )
                };
                self.key(vk, ctrl, shift, repeat, now).then_some(LRESULT(0))
            }
            WM_CLOSE => {
                self.close();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    pub(super) fn close(&mut self) {
        self.closed = true;
        self.sharing = None;
        self.gif.cancel_queued();
        self.closing.store(true, Ordering::SeqCst);
        // SAFETY: our window: hidden at once, destroyed when the loop drops it.
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        self.tip = None;
        self.tip_stale = false;
        if let Some(p) = self.player.as_mut() {
            p.pause();
        }
        if self.gif.panel.is_some() {
            snip_media::release_gif_device();
        }
    }

    /// A key: Esc closes the volume flyout; Tab and Shift+Tab move the keyboard focus;
    /// Enter and Space press the focused button; the rest is [`clip_key`]'s. False when it
    /// is not the window's.
    fn key(&mut self, vk: u16, ctrl: bool, shift: bool, repeat: bool, now: Instant) -> bool {
        if let Some(taken) = self.delete_ask_key(vk, ctrl, shift, repeat, now) {
            return taken;
        }
        if let Some(taken) = self.gif_key(vk, ctrl, shift, repeat, now) {
            return taken;
        }
        if vk == VK_ESCAPE.0 && self.flyout_open() {
            self.close_flyout(now);
            return true;
        }
        if vk == VK_ESCAPE.0 && !ctrl && !repeat && self.gif.cancel_queued() {
            return true;
        }
        if vk == VK_TAB.0 && !ctrl {
            self.rest_on(None, now);
            self.move_focus(shift);
            return true;
        }
        if (vk == VK_RETURN.0 || vk == VK_SPACE.0)
            && !ctrl
            && let Some(a) = self.focus.and_then(action_of)
        {
            if !repeat {
                self.rest_on(None, now);
                self.act(a, now, true);
            }
            return true;
        }
        if let Some(a) = trim_key(vk, ctrl, self.trim.is_some(), repeat) {
            self.rest_on(None, now);
            self.act(a, now, true);
            return true;
        }
        // Left and Right move a focused trim handle one frame.
        if (vk == VK_LEFT.0 || vk == VK_RIGHT.0)
            && !ctrl
            && let Some(id) = self.focus.filter(|f| is_handle(*f))
        {
            self.rest_on(None, now);
            self.nudge_handle(id, if vk == VK_LEFT.0 { -1 } else { 1 });
            return true;
        }
        match clip_key(vk, ctrl, repeat) {
            Some(a) => {
                self.rest_on(None, now);
                self.act(a, now, true);
                true
            }
            None => false,
        }
    }

    /// Tab (Shift+Tab, `backwards`): the focus to the next control, inside the volume
    /// flyout while it is open.
    fn move_focus(&mut self, backwards: bool) {
        let next = match self.flyout.as_ref().filter(|_| self.flyout_open()) {
            Some(f) => Some(f.bar.next_focus(self.focus, backwards)),
            None => next_clip_focus(&self.bar, self.focus_lead(), self.focus, backwards),
        };
        self.set_focus(next);
    }

    /// What takes the focus before the clip bar: the timeline's thumb with a clip loaded;
    /// in trim mode its handles, unless a trim runs (they are locked then).
    fn focus_lead(&self) -> &'static [ControlId] {
        focus_lead_for(
            self.trim.is_some(),
            self.trim_running(),
            self.player.is_some(),
        )
    }

    /// The keyboard focus on `to`: the rings repaint where they were and where they go.
    pub(super) fn set_focus(&mut self, to: Option<ControlId>) {
        if to == self.focus {
            return;
        }
        self.focus = to;
        self.parts.push(self.time_area());
        self.parts.push(self.timeline_area());
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
    }

    fn min_size(&self, lp: LPARAM) {
        let (w, h) = (self.px(MIN_CLIENT_DIP.0), self.px(MIN_CLIENT_DIP.1));
        let outer = frame_outer_for(
            Rect {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
            self.scale * 96 / 100,
        );
        snip_win::message_data::update::<MINMAXINFO>(lp, |info| {
            info.ptMinTrackSize.x = outer.right - outer.left;
            info.ptMinTrackSize.y = outer.bottom - outer.top;
        });
    }

    fn on_timeline(&self, p: Point) -> bool {
        let area = if self.trim.is_some() {
            // The strip and its handles, not the readouts above.
            let side = self.px(HANDLE_DIP);
            let line = self.px(2.0);
            let t = self.layout.timeline;
            Rect {
                left: t.left - side,
                top: t.top - line,
                right: t.right + side,
                bottom: t.bottom + line,
            }
        } else {
            self.timeline_area()
        };
        area.contains(p) && self.player.is_some()
    }

    /// The trim handle under `p`, in trim mode while no trim runs.
    fn handle_at(&self, p: Point) -> Option<ControlId> {
        if self.trim.is_none() || self.trim_running() {
            return None;
        }
        self.timeline.hit_handle(p, self.scale)
    }

    pub(super) fn dragging_handle(&self) -> bool {
        self.trim.is_some_and(|t| t.drag.is_some())
    }

    /// The frame a click or a drag at `x` on the timeline seeks to: held inside the kept
    /// part in trim mode.
    pub(super) fn scrub_frame(&self, x: i32) -> u64 {
        seek_frame_at(&self.timeline, x, self.frames, self.span())
    }

    /// The release may be farther along than the last mouse move Windows delivered.
    fn drag_timeline(&mut self, x: i32) -> bool {
        if self.scrubbing.is_some() {
            let f = self.scrub_frame(x);
            if f != self.position {
                self.seek(f);
            }
        } else if let Some(d) = self.trim.and_then(|t| t.drag) {
            let f = d.frame_at(&self.timeline, x, self.frames);
            self.move_handle(d.id, f);
        } else {
            return false;
        }
        true
    }

    fn mouse_move(&mut self, p: Point, now: Instant) {
        if !self.tracking_leave {
            self.tracking_leave = track_leave(self.hwnd);
        }
        self.pointer = Some(p);
        if self.delete_ask_mouse_move(p, now)
            || self.gif_mouse_move(p, now)
            || self.drag_timeline(p.x)
        {
            return;
        }
        if self.dragging_volume {
            if let Some(f) = &self.flyout {
                let v = f.slider.value_at(p.x) / 100.0;
                self.set_volume(v, now);
            }
            return;
        }
        if self.tip_warm.is_some_and(|r| !r.contains(p)) {
            self.tip_warm = None;
        }
        let mut tip;
        let open = self.flyout_presence.shown();
        if let Some(f) = self.flyout.as_mut().filter(|_| open) {
            if f.bar.hover(Some(p)) {
                let r = f.bar.rect.grow(dip_to_px(SHADOW_DIP, self.scale));
                self.parts.push(r);
            }
            let slider_over = Self::on_volume_slider(f, p, self.scale);
            tip = f
                .bar
                .controls
                .iter()
                .find(|c| c.rect.contains(p))
                .map(|c| c.id);
            if slider_over != self.volume_slider_hover {
                self.volume_slider_hover = slider_over;
                self.sync_volume_thumb(now);
            }
        } else {
            if self.volume_slider_hover {
                self.volume_slider_hover = false;
                self.sync_volume_thumb(now);
            }
            if self.bar.hover(Some(p)) {
                self.parts.push(self.time_area());
            }
            tip = self.bar.hit(p);
        }
        let over = !self.flyout_open() && self.on_timeline(p);
        let handle = if over { self.handle_at(p) } else { None };
        if over != self.timeline_hover || handle != self.handle_hover {
            self.timeline_hover = over;
            self.handle_hover = handle;
            self.sync_timeline_motion(now);
        }
        if over {
            tip = Some(handle.unwrap_or(ControlId::ClipTimeline));
        }
        let warm = self.tip_warm;
        self.rest_on(tip, now);
        if tip.is_none() {
            // Between buttons on the same bar, stay warm so moving onto the next button
            // switches without delay.
            self.tip_warm = warm;
        }
        // The timeline's tooltip, once shown, follows the pointer: coalesced to vsync.
        if over
            && self.tip_presence.shown()
            && self
                .rest
                .is_some_and(|(id, _)| id == ControlId::ClipTimeline)
        {
            self.tip_dirty = true;
        }
    }

    pub(super) fn left_down(&mut self, p: Point, now: Instant) {
        self.rest_on(None, now);
        self.tip_presence.set(false, now);
        // The focus rings are the keyboard's: a click puts them away.
        self.set_focus(None);
        if self.delete_ask_left_down(p) || self.gif_left_down(p, now) {
            return;
        }
        if let Some(f) = self.flyout.clone().filter(|_| self.flyout_open()) {
            if Self::on_volume_slider(&f, p, self.scale) {
                self.dragging_volume = true;
                self.volume_slider_hover = true;
                self.sync_volume_thumb(now);
                self.capture();
                let v = f.slider.value_at(p.x) / 100.0;
                self.set_volume(v, now);
                return;
            }
            if let Some(id) = f.bar.hit(p) {
                self.press(id);
                return;
            }
            if !f.bar.rect.contains(p) {
                // A click outside closes the flyout and does nothing else (light dismiss),
                // except on the Volume button, whose click closes it too.
                self.close_flyout(now);
            }
            return;
        }
        if let Some(id) = self.bar.hit(p) {
            self.press(id);
            return;
        }
        if let Some(id) = self.handle_at(p) {
            self.grab_handle(id, p, now);
            return;
        }
        if self.on_timeline(p) {
            let was = self.playing;
            if let Some(pl) = self.player.as_mut()
                && was
            {
                pl.pause();
            }
            self.scrubbing = Some(was);
            self.sync_timeline_motion(now);
            self.capture();
            self.parts.push(self.timeline_area());
            let f = self.scrub_frame(p.x);
            self.seek(f);
            return;
        }
        if (self.player.is_some() || self.not_ready && self.stand_in.is_some())
            && fit_video(self.layout.plate, self.video).contains(p)
        {
            self.play_pause(now);
        }
    }

    fn press(&mut self, id: ControlId) {
        self.pressed = Some(id);
        let open = self.flyout_open();
        let bar = match self.flyout.as_mut().filter(|_| open) {
            Some(f) => &mut f.bar,
            None => &mut self.bar,
        };
        mark_pressed(bar, id, false);
        self.capture();
        self.parts.push(self.time_area());
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
    }

    pub(super) fn left_up(&mut self, p: Point, now: Instant) {
        if self.delete_ask_left_up(p, now) || self.gif_left_up(p, now) {
            return;
        }
        let pressed = self.pressed;
        let in_flyout = self.flyout_open();
        if !self.gif_open() && !self.gif_asking() && !self.delete_ask.asking() {
            self.drag_timeline(p.x);
        }
        self.end_drags(now);
        if let Some(id) = pressed {
            let hit = if in_flyout {
                self.flyout.as_ref().and_then(|f| f.bar.hit(p))
            } else {
                self.bar.hit(p)
            };
            if hit == Some(id)
                && let Some(a) = action_of(id)
            {
                self.act(a, now, false);
            }
        }
    }

    /// Lets go of a press, a scrub or the volume's drag.
    pub(super) fn end_drags(&mut self, now: Instant) {
        if let Some(was) = self.scrubbing.take() {
            if was && let Some(p) = self.player.as_mut() {
                p.play();
            }
            self.playing = was;
            self.set_mark(!was, now);
            self.relayout_bar();
            self.sync_timeline_motion(now);
            self.parts.push(self.timeline_area());
        }
        if let Some(d) = self.trim.as_mut().and_then(|t| t.drag.take()) {
            if d.played
                && let Some(p) = self.player.as_mut()
            {
                p.play();
            }
            self.sync_timeline_motion(now);
            self.parts.push(self.timeline_area());
        }
        if self.dragging_volume {
            self.dragging_volume = false;
            self.sync_volume_thumb(now);
        }
        if let Some(id) = self.pressed.take() {
            for bar in
                std::iter::once(&mut self.bar).chain(self.flyout.as_mut().map(|f| &mut f.bar))
            {
                if let Some(c) = bar.controls.iter_mut().find(|c| c.id == id)
                    && c.state == ControlState::Pressed
                {
                    c.state = ControlState::Normal;
                }
                bar.hover(self.pointer);
            }
            self.parts.push(self.time_area());
            if let Some(r) = self.flyout_area() {
                self.parts.push(r);
            }
        }
        self.delete_ask_cancel_press();
        self.gif_cancel_press(now);
        // SAFETY: plain call; releasing a capture we may not hold does nothing.
        let _ = unsafe { ReleaseCapture() };
    }

    pub(super) fn capture(&self) {
        // SAFETY: our window, on its thread.
        let _ = unsafe { SetCapture(self.hwnd) };
    }

    /// Does `a`, asked for from the keyboard (`keys`) or with the mouse.
    fn act(&mut self, a: ClipAction, now: Instant, keys: bool) {
        if !offered(a, self.bar_state.temporary) {
            info!(?a, "clip: not offered for a temporary clip");
            return;
        }
        info!(?a, "clip");
        match a {
            ClipAction::PlayPause => self.play_pause(now),
            ClipAction::StepBack => self.step(-1, now),
            ClipAction::StepForward => self.step(1, now),
            ClipAction::Mute => self.set_muted(!self.muted, now),
            ClipAction::Volume => {
                if self.flyout_open() {
                    self.close_flyout(now);
                } else {
                    self.open_flyout(now);
                }
            }
            ClipAction::Trim => self.trim_requested(now, keys),
            ClipAction::TrimApply => self.trim_apply(now),
            ClipAction::TrimCancel => self.trim_cancel(now),
            ClipAction::Gif => self.gif_requested(now, keys),
            ClipAction::Copy => self.copy(),
            ClipAction::SaveAs => self.save_as(),
            ClipAction::Share => self.share(),
            ClipAction::OpenFolder => self.open_folder(),
            ClipAction::Delete => self.delete(now),
        }
    }

    fn open_flyout(&mut self, now: Instant) {
        let Some(button) = self.control_rect(ControlId::ClipVolume) else {
            return;
        };
        let mut f = volume_flyout(button, self.scale, self.volume, self.muted);
        f.bar.hover(self.pointer);
        self.flyout_anims = bar_animations(Some(&f.bar), self.animate, now);
        self.volume_slider_hover = self
            .pointer
            .is_some_and(|p| Self::on_volume_slider(&f, p, self.scale));
        self.volume_thumb
            .snap(if self.volume_slider_hover { 7.0 } else { 6.0 });
        self.flyout = Some(f);
        self.flyout_presence.set(true, now);
        if self.timeline_hover || self.handle_hover.is_some() {
            self.timeline_hover = false;
            self.handle_hover = None;
            self.sync_timeline_motion(now);
        }
        self.rest_on(None, now);
        if self.focus.is_some() {
            // Opened from the keyboard: the focus goes into it.
            self.set_focus(Some(ControlId::ClipMute));
        }
        self.bar.hover(None);
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
        self.parts.push(self.time_area());
    }

    pub(super) fn close_flyout(&mut self, now: Instant) {
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
        self.flyout_presence.set(false, now);
        self.volume_slider_hover = false;
        self.sync_volume_thumb(now);
        self.rest_on(None, now);
        if self.focus == Some(ControlId::ClipMute) {
            self.set_focus(Some(ControlId::ClipVolume));
        }
        if !self.animate {
            self.flyout = None;
        }
        self.bar.hover(self.pointer);
        self.parts.push(self.time_area());
    }
}
