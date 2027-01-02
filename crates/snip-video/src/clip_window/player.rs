//! Playing, seeking, sound and the timeline.

use super::*;

/// The time under the pointer on the timeline, to the hundredth: "0:18.40", "1:02:03.07".
pub(crate) fn timeline_time(ms: u64) -> String {
    format!("{}.{:02}", format_elapsed(ms), (ms % 1000) / 10)
}

/// The timeline's tooltip, in the pixels of `row` (the timeline's row) and `bounds`:
/// `ms` (the time of the frame a click at the pointer's `x` seeks to, to the hundredth)
/// centred over the pointer, held to the track's ends, above the row, kept inside
/// `bounds`.
pub(crate) fn timeline_tooltip(row: Rect, x: i32, ms: u64, scale: u32, bounds: Rect) -> Tooltip {
    let x = x.clamp(row.left, row.right.max(row.left));
    tooltip_above(timeline_time(ms), x, (row.top, row.bottom), scale, bounds)
}

impl State {
    /// Shows the window at once on the recording's first frame `texture`, sized to it, the
    /// clip's length `duration_ms` as recorded, its controls waiting for the clip.
    pub(super) fn show_stand_in(&mut self, texture: &ID3D11Texture2D, duration_ms: u64) {
        let image = match self.renderer.texture_image(texture) {
            Ok(i) => i,
            Err(e) => {
                warn!("clip: no stand-in frame ({e}); it shows with the clip");
                return;
            }
        };
        self.video = image.size();
        self.stand_in = Some(image);
        self.not_ready = true;
        self.duration_ms = duration_ms;
        self.bar_state.duration_ms = duration_ms;
        self.fit_window_to_video();
        self.relayout();
        self.show_window();
    }

    /// Opens the player on a worker (again after a graphics reset, at `resume`).
    pub(super) fn load(&mut self, resume: Option<Resume>) {
        self.loading = true;
        self.awaiting = true;
        self.sharing = None;
        let external = self.external.clone();
        let trim = self.opening_trim.clone();
        let held = self.opening_held.take();
        if external.is_some() {
            self.set_busy(Some("Opening video…".to_owned()), Instant::now());
            self.relayout_bar();
        }
        let generation = self.renderer.generation();
        let (path, device, tx, wake, closing) = (
            self.path.clone(),
            self.renderer.device(),
            self.tx.clone(),
            self.wake.clone(),
            Arc::clone(&self.closing),
        );
        // Counted from here (a fragmented clip is remuxed in place), so the helper does not
        // end before the worker has removed its temporary.
        let worker = TempWorker::new();
        let spawned = std::thread::Builder::new()
            .name("facet-clip-open".into())
            .spawn(move || {
                let started = Instant::now();
                let _trim = trim;
                let remuxing = || {
                    let _ = tx.send(Done::Remuxing);
                    wake();
                };
                let cancelled = || closing.load(Ordering::SeqCst);
                let r = if let Some(guard) = external {
                    load_external(&guard, &path, &cancelled, || play_file(&path, &device))
                        .map_err(str::to_owned)
                } else {
                    load_held(held, &remuxing, |remuxing| {
                        load_clip(&path, &device, remuxing, &cancelled).map_err(|e| e.to_string())
                    })
                };
                drop(worker);
                info!(
                    ms = started.elapsed().as_millis() as u64,
                    ok = r.is_ok(),
                    "clip: player opened"
                );
                let _ = tx.send(Done::Loaded(r, resume, generation));
                wake();
            });
        if let Err(e) = spawned {
            warn!("clip: no thread to open the clip: {e}");
            self.loaded(Err(e.to_string()), None, generation, Instant::now());
        }
    }

    pub(super) fn loaded(
        &mut self,
        r: Result<Player, String>,
        resume: Option<Resume>,
        generation: u64,
        now: Instant,
    ) {
        if r.is_ok() && generation != self.renderer.generation() {
            // A graphics reset while it opened: its frames are on the lost device. Opened
            // again on the new one, where it was meant to start.
            info!("clip: the player opened on a lost device; it opens again");
            if let Ok(p) = r {
                drop_elsewhere("facet-clip-close", p);
            }
            self.load(resume);
            return;
        }
        self.loading = false;
        self.opening_trim = None;
        self.not_ready = false;
        self.set_busy(None, now);
        match r {
            Ok(mut p) => {
                p.set_volume(self.volume);
                p.set_muted(self.muted);
                if let Some(t) = self.trim {
                    p.set_loop_range(Some(t.range));
                }
                self.frames = p.frames();
                self.video = p.size();
                self.duration_ms =
                    u64::try_from(p.duration() / (TICKS_PER_SECOND / 1000)).unwrap_or(0);
                self.bar_state.duration_ms = self.duration_ms;
                if let Some(r) = resume {
                    p.seek_frame(r.frame);
                    self.position = r.frame;
                }
                if opens_playing(resume, self.play_queued) {
                    p.play();
                } else if resume.is_none() {
                    // Paused on the first frame: the play mark shows with it. In a window
                    // already showing (a trimmed clip opened in its place) it fades in; on
                    // a cold open it is there with the first frame, as the window is.
                    if self.shown {
                        self.set_mark(true, now);
                    } else {
                        self.mark = HintOpacity::full(now);
                    }
                }
                p.set_wake(Arc::clone(&self.wake));
                self.play_queued = false;
                self.playing = p.is_playing();
                self.snap_play_glyph(play_icon(self.playing), now);
                self.player = Some(p);
                if !self.shown {
                    self.fit_window_to_video();
                }
            }
            Err(reason) => {
                if self.external.is_some() {
                    self.external = Some(Arc::default());
                }
                warn!("clip: cannot open");
                if self.play_queued {
                    self.play_queued = false;
                    self.glyphs.set(ControlId::ClipPlay, PLAY_ICON, now);
                }
                self.awaiting = false;
                let line = if self.external.is_some() {
                    reason.as_str()
                } else {
                    OPEN_FAILED
                };
                self.show_toast(ToastKind::Problem, line);
                self.show_window();
            }
        }
        self.relayout();
        self.gif_finish_load(now);
    }

    /// Before it first shows: the window sized to the video on the monitor it is on.
    fn fit_window_to_video(&mut self) {
        let Ok((work, scale)) = cursor_work_area() else {
            return;
        };
        let size = client_for(self.video, work.size(), scale);
        let client = centred_client(size, work, scale);
        let outer = frame_outer_for(client, scale * 96 / 100);
        // SAFETY: our window, on its thread. The WM_SIZE it sends finds the state borrowed
        // and goes to the default handling; the size is read again below.
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                outer.left,
                outer.top,
                outer.right - outer.left,
                outer.bottom - outer.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        self.scale = frame_scale(self.hwnd.0 as isize);
        self.resized();
    }

    pub(super) fn show_window(&mut self) {
        if self.shown {
            return;
        }
        self.shown = true;
        self.whole = true;
        if self.shown_image.is_none() {
            self.first_image = Presence::new(TIP, self.animate);
        }
        self.paint(Instant::now());
        if let Err(e) = snip_win::taskbar::identify(self.hwnd.0 as isize) {
            warn!("clip: cannot group taskbar button: {e}");
        }
        // SAFETY: our window, on its thread.
        let _ = unsafe { ShowWindow(self.hwnd, SW_SHOWNORMAL) };
        // As the editor: a show whose activation Windows refuses (opened from the
        // notification centre) leaves the window behind; it is raised in the same call.
        let shown = snip_win::front::bring_shown(self.hwnd.0 as isize);
        let t = shown.front;
        if let Some(r) = &shown.raise {
            if r.raised && r.covered_after.is_empty() {
                info!(covered_before = ?r.covered_before, before = shown.before, "clip: the show left it behind; raised to the top at once");
            } else {
                warn!(raised = r.raised, covered_before = ?r.covered_before, covered_after = ?r.covered_after, before = shown.before, "clip: the show left it behind and the raise did not put it on top");
            }
        }
        self.open_trace.start(Instant::now());
        info!(
            ms = self.opened.elapsed().as_millis() as u64,
            since_stop_ms = self.stopped_at.map(|t| t.elapsed().as_millis() as u64),
            frame = self.shown_image.is_some(),
            stand_in = self.stand_in.is_some(),
            foreground = t.ours,
            set = t.set,
            attach_tried = t.attach_tried,
            attached = t.attached,
            "clip: window shown"
        );
    }

    /// Takes the player's newest frame at `now`, if any: the plate repaints.
    pub(super) fn take_frame(&mut self, now: Instant) {
        let Some(p) = self.player.as_mut() else {
            return;
        };
        let Some(texture) = p.frame() else {
            return;
        };
        let texture = texture.clone();
        let p_shown = p.frame_shown();
        let provisional = p.frame_is_provisional();
        let key = texture.as_raw() as usize;
        if !self.images.iter().any(|(k, _)| *k == key) {
            match self.renderer.texture_image(&texture) {
                Ok(i) => {
                    self.images.push((key, i));
                    // A clip opened again (the trimmed copy) leaves the old one's frame:
                    // dropped once the new player's are all there.
                    if self.images.len() > PLAYER_TEXTURES {
                        self.images.remove(0);
                    }
                }
                Err(e) => {
                    warn!("clip: cannot show a frame: {e}");
                    return;
                }
            }
        }
        self.shown_image = Some(key);
        self.shown_texture = Some(texture);
        if !self.first_image.shown() {
            self.first_image.set(true, now);
        }
        // A provisional picture (the seek's frame has not ticked yet; it may still be the frame
        // before) shows, but the window still waits for the real frame and never takes it as
        // the frame sought. Otherwise taken from the player only now that its image exists: a
        // frame that failed to show is never the one a step goes from.
        if provisional {
            self.parts.push(self.layout.plate);
            return;
        }
        self.shown_frame = p_shown;
        self.awaiting = false;
        self.parts.push(self.layout.plate);
        // Paused: the playhead stays on the picture, also when a frame made before the pause
        // comes after it.
        if !self.playing && self.scrubbing.is_none() && !self.dragging_handle() {
            self.sync_paused_playhead();
        }
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            info!(
                ms = self.opened.elapsed().as_millis() as u64,
                since_stop_ms = self.stopped_at.map(|t| t.elapsed().as_millis() as u64),
                "clip: first frame, playable"
            );
        }
    }

    /// Follows the player: playing or not, where the playhead is.
    pub(super) fn follow_player(&mut self, now: Instant) {
        let Some(p) = self.player.as_ref() else {
            return;
        };
        let snap = p.snapshot();
        if let Some(e) = &snap.error
            && self.playing
        {
            warn!("clip: playback stopped: {e}");
            if self.external.is_some() {
                self.show_toast(
                    ToastKind::Problem,
                    "Can’t play the video. Check the drive or network connection",
                );
            }
        }
        let (playing, f) = (snap.playing, snap.position_frame);
        if self.scrubbing.is_none() && !self.dragging_handle() && playing != self.playing {
            // Only the player's end (or a failure) stops it: the window's own pauses set
            // `self.playing` as they pause.
            let ended = self.playing && snap.error.is_none();
            self.playing = playing;
            self.glyphs
                .set(ControlId::ClipPlay, play_icon(playing), now);
            self.set_mark(!playing, now);
            self.relayout_bar();
            if ended {
                // Played to its end: the playhead and the picture on the last frame.
                self.seek(self.frames.saturating_sub(1));
                return;
            }
        }
        if playing && !self.awaiting && f != self.position {
            self.move_playhead(f);
        }
    }

    /// The playhead on `frame`: the timeline where it moved, the time where it reads
    /// differently.
    fn move_playhead(&mut self, frame: u64) {
        self.position = frame;
        let t = self.timeline_at(frame);
        if t != self.timeline {
            self.parts.push(self.timeline_area());
        }
        self.timeline = t;
        let ms = self.ms_of(frame);
        let before = self.bar_state.position_ms;
        self.bar_state.position_ms = ms;
        // Trim mode reads to the millisecond, else to the second.
        let differs = if self.trim.is_some() {
            ms != before
        } else {
            ms / 1000 != before / 1000
        };
        if differs {
            self.parts.push(self.time_area());
        }
    }

    pub(super) fn fps(&self) -> u8 {
        self.player.as_ref().map_or(30, Player::fps)
    }

    /// When frame `frame` starts: to the nearest millisecond in trim mode (as its
    /// readouts), else to the millisecond before (the time counts whole seconds).
    pub(super) fn ms_of(&self, frame: u64) -> u64 {
        if self.trim.is_some() {
            return exact_ms(frame, self.fps()).min(self.duration_ms);
        }
        let ticks = time_of(frame, self.fps());
        u64::try_from(ticks / (TICKS_PER_SECOND / 1000))
            .unwrap_or(0)
            .min(self.duration_ms)
    }

    /// The timeline with its playhead on `frame` (and in trim mode the kept part).
    pub(super) fn timeline_at(&self, frame: u64) -> TimelineBar {
        let kept = self.trim.map(|t| (t.range.first, t.range.last));
        timeline_bar(self.layout.timeline, self.frames.max(1), frame, kept)
    }

    /// The frames the playhead keeps to: the kept part in trim mode, else the clip.
    pub(super) fn span(&self) -> (u64, u64) {
        match self.trim {
            Some(t) => (t.range.first, t.range.last),
            None => (0, self.frames.saturating_sub(1)),
        }
    }

    pub(super) fn seek(&mut self, frame: u64) {
        let last = self.frames.saturating_sub(1);
        let frame = frame.min(last);
        if let Some(p) = self.player.as_mut() {
            p.seek_frame(frame);
            self.awaiting = true;
        }
        self.move_playhead(frame);
    }

    /// The paused playhead on the frame on screen (see [`paused_playhead`]).
    fn sync_paused_playhead(&mut self) {
        let shown = self.shown_frame;
        let frame = paused_playhead(self.position, shown, self.awaiting);
        if frame != self.position {
            self.move_playhead(frame);
        }
    }

    pub(super) fn play_pause(&mut self, now: Instant) {
        let (first, last) = self.span();
        let Some(p) = self.player.as_mut() else {
            // Before the clip can play: the press is kept (a second one takes it back), and
            // the button turns at once as it does when playback starts.
            if self.not_ready || self.loading {
                self.play_queued = !self.play_queued;
                self.glyphs
                    .set(ControlId::ClipPlay, play_icon(self.play_queued), now);
                self.relayout_bar();
            }
            return;
        };
        if p.is_playing() {
            p.pause();
            self.playing = false;
            self.sync_paused_playhead();
        } else {
            if self.position >= last {
                // At the end (of the kept part): from the start again.
                p.seek_frame(first);
                self.awaiting = true;
                self.move_playhead(first);
            }
            if let Some(p) = self.player.as_mut() {
                p.play();
            }
        }
        self.playing = self.player.as_ref().is_some_and(Player::is_playing);
        self.glyphs
            .set(ControlId::ClipPlay, play_icon(self.playing), now);
        self.set_mark(!self.playing, now);
        self.relayout_bar();
    }

    pub(super) fn step(&mut self, by: i64, now: Instant) {
        if self.player.is_none() {
            return;
        }
        if self.playing {
            if let Some(p) = self.player.as_mut() {
                p.pause();
            }
            self.playing = false;
            self.glyphs.set(ControlId::ClipPlay, PLAY_ICON, now);
            self.sync_paused_playhead();
            self.set_mark(true, now);
            self.relayout_bar();
        }
        let shown = self.shown_frame;
        if let Some(to) = step_target(self.position, shown, self.awaiting, by, self.span()) {
            self.seek(to);
        }
    }

    pub(super) fn set_muted(&mut self, muted: bool, now: Instant) {
        self.muted = muted;
        self.glyphs.set(
            ControlId::ClipVolume,
            if muted { MUTE_ICON } else { VOLUME_ICON },
            now,
        );
        if let Some(p) = self.player.as_mut() {
            p.set_muted(muted);
        }
        self.bar_state.muted = muted;
        self.relayout_bar();
        self.relayout_flyout();
    }

    pub(super) fn set_volume(&mut self, volume: f32, now: Instant) {
        self.volume = volume.clamp(0.0, 1.0);
        if let Some(p) = self.player.as_mut() {
            p.set_volume(self.volume);
        }
        if self.muted && self.volume > 0.0 {
            self.set_muted(false, now);
        }
        self.relayout_flyout();
    }

    /// Updates the bar's busy text ("Trimming N%", "Preparing…") and starts its 167 ms
    /// linear cross-fade (`TIP`) when entering or leaving busy state.
    pub(super) fn set_busy(&mut self, busy: Option<String>, now: Instant) {
        let was = self.bar_state.busy.take();
        match (&was, &busy) {
            (None, Some(_)) => {
                self.busy_ghost = None;
                self.busy_presence.set(true, now);
            }
            (Some(old), None) => {
                self.busy_ghost = Some(old.clone());
                self.busy_presence.set(false, now);
            }
            _ => {}
        }
        self.bar_state.busy = busy;
        if was != self.bar_state.busy {
            self.parts.push(self.time_area());
        }
    }

    /// Feeds the current bar and bar state into `bar_swap` (`BLEND` cross-fade on trim toggle).
    pub(super) fn sync_bar_swap(&mut self, now: Instant) {
        feed_bar_swap(
            &mut self.bar_swap,
            &mut self.bar_fed,
            &self.bar,
            &self.bar_state,
            now,
        );
    }

    /// Updates timeline track thickness, thumb dot radius and trim handle hover/press blends.
    pub(super) fn sync_timeline_motion(&mut self, now: Instant) {
        let active = self.timeline_hover || self.scrubbing.is_some();
        let track_target = if active { 6.0 } else { 4.0 };
        let thumb_target = snip_render::thumb_centre_dip(if self.scrubbing.is_some() {
            ControlState::Pressed
        } else if self.timeline_hover {
            ControlState::Hovered
        } else {
            ControlState::Normal
        });
        let mut dirty = self.timeline_track.set(track_target, now, self.animate);
        dirty |= self.timeline_thumb.set(thumb_target, now, self.animate);
        let drag_id = self.trim.and_then(|t| t.drag.map(|d| d.id));
        let locked = self.trim_running();
        for (i, id) in [ControlId::TrimStart, ControlId::TrimEnd]
            .into_iter()
            .enumerate()
        {
            let state = if drag_id == Some(id) {
                ControlState::Pressed
            } else if self.handle_hover == Some(id) && !locked {
                ControlState::Hovered
            } else {
                ControlState::Normal
            };
            if state != self.handle_states[i] {
                self.handle_states[i] = state;
                self.handle_looks.set(id, state, now);
                dirty = true;
            }
        }
        if dirty {
            self.parts.push(self.timeline_area());
        }
    }

    pub(super) fn on_volume_slider(f: &VolumeFlyout, p: Point, scale: u32) -> bool {
        f.slider.thumb.contains(p) || f.slider.track.grow(dip_to_px(8.0, scale)).contains(p)
    }

    pub(super) fn sync_volume_thumb(&mut self, now: Instant) {
        let target = if self.dragging_volume {
            5.0
        } else if self.volume_slider_hover {
            7.0
        } else {
            6.0
        };
        if self.volume_thumb.set(target, now, self.animate)
            && let Some(r) = self.flyout_area()
        {
            self.parts.push(r);
        }
    }

    pub(super) fn snap_play_glyph(&mut self, icon: char, now: Instant) {
        self.glyphs.retain(|k| *k != ControlId::ClipPlay);
        self.glyphs.set(ControlId::ClipPlay, icon, now);
    }

    pub(super) fn set_mark(&mut self, shown: bool, now: Instant) {
        let to = if shown { 1.0 } else { 0.0 };
        if self.mark.to == to {
            return;
        }
        self.mark = if self.animate {
            self.mark.towards(to, now)
        } else {
            HintOpacity {
                from: to,
                to,
                since: now,
            }
        };
        self.parts.push(self.mark_area());
    }
}

/// The frame a paused playhead stands on: the one on screen. A player paused mid-play may
/// still hand over a frame it made before the pause, so its last reported position can be a
/// frame or more off the picture. While a seek is on its way (or before any frame came) the
/// playhead is the frame sought.
pub(super) fn paused_playhead(position: u64, shown: Option<u64>, awaiting: bool) -> u64 {
    match shown {
        Some(n) if !awaiting => n,
        _ => position,
    }
}

/// Where Left or Right (`by` frames) goes from a paused playhead: `None` when that is outside
/// `span` (the clip, or the kept part in trim mode) or no move.
pub(super) fn step_target(
    position: u64,
    shown: Option<u64>,
    awaiting: bool,
    by: i64,
    span: (u64, u64),
) -> Option<u64> {
    let from = paused_playhead(position, shown, awaiting);
    let to = from.saturating_add_signed(by);
    (to != from && (span.0..=span.1).contains(&to)).then_some(to)
}
