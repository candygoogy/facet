//! Recovery and painting.

use super::*;

/// Pre-seeds the clip window's glyph and handle [`Looks`] outside paint so updates never allocate.
pub(super) fn initial_looks(
    animate: bool,
    now: Instant,
) -> (Looks<ControlId, char>, Looks<ControlId, ControlState>) {
    let mut glyphs = Looks::new(animate, |_, _| STATE_BLEND);
    glyphs.set(ControlId::ClipPlay, PLAY_ICON, now);
    glyphs.set(ControlId::ClipVolume, VOLUME_ICON, now);
    let mut handles = Looks::new(animate, button_pace);
    handles.set(ControlId::TrimStart, ControlState::Normal, now);
    handles.set(ControlId::TrimEnd, ControlState::Normal, now);
    (glyphs, handles)
}

/// The play mark on the paused video: a disc of radius `r` around `c` with the play glyph
/// (`glyph` pixels) in it, blended at `opacity`. The fade's layer is made no larger than
/// the disc and its antialiased edge: unbounded, Direct2D made it the size of the whole
/// clip window on every paint of the paused video, at rest too.
fn paint_play_mark(p: &mut Painter<'_>, c: PointF, r: f32, glyph: f32, opacity: f32) {
    let edge = r + 2.0;
    let around = RectF {
        left: c.x - edge,
        top: c.y - edge,
        right: c.x + edge,
        bottom: c.y + edge,
    };
    p.opacity_within(around, opacity, |p| paint_play_mark_opaque(p, c, r, glyph));
}

/// What [`paint_play_mark`] blends: the disc and its glyph at full opacity.
fn paint_play_mark_opaque(p: &mut Painter<'_>, c: PointF, r: f32, glyph: f32) {
    p.fill_ellipse(c, r, r, MARK_DISC);
    let style = TextStyle {
        family: ICON_FONT,
        size: glyph,
        weight: 400,
        align: TextAlign::Center,
    };
    let mut buf = [0u8; 4];
    p.text(
        PLAY_ICON.encode_utf8(&mut buf),
        RectF {
            left: c.x - r,
            top: c.y - r,
            right: c.x + r,
            bottom: c.y + r,
        },
        &style,
        [0xff, 0xff, 0xff, 0xff],
    );
}

impl State {
    fn needs_recovery(&self) -> bool {
        self.built_on != self.renderer.generation() || self.renderer.device_lost()
    }

    /// After a graphics reset: a new swap chain, and the player again on the new device at
    /// the frame it was on.
    fn recover(&mut self) -> bool {
        self.target = None;
        self.images.clear();
        self.stand_in = None;
        self.shown_image = None;
        self.shown_texture = None;
        self.shown_frame = None;
        let old = self.player.take();
        let resume = old.as_ref().map(|p| Resume {
            frame: p.position_frame(),
            playing: p.is_playing(),
        });
        if let Some(p) = old {
            drop_elsewhere("facet-clip-close", p);
        }
        let r = &self.renderer;
        match r
            .recover_if_lost()
            .and_then(|_| r.for_paced_window(self.hwnd.0 as isize, true))
        {
            Ok(t) => {
                self.built_on = self.renderer.generation();
                self.target = Some(t);
                self.whole = true;
                self.backdrop = Backdrop::new(0.0);
                self.toast_backdrop = Backdrop::new(0.0);
                self.tip_backdrop = Backdrop::new(0.0);
                self.gif.new_backdrops();
                self.delete_ask.new_backdrop();
                self.tip = None;
                if resume.is_some() {
                    info!("clip: graphics device recovered; the player opens again");
                    self.load(resume);
                }
                // The strip's frames were on the lost device: made again.
                self.stop_strip();
                self.thumbs.clear();
                if self.trim.is_some() {
                    self.request_strip();
                }
                true
            }
            Err(e) => {
                warn!("clip: cannot recover from the graphics reset: {e}");
                false
            }
        }
    }

    /// Paints what waits (its parts, or everything) and presents it.
    pub(super) fn paint(&mut self, now: Instant) {
        if !self.whole && self.parts.is_empty() {
            return;
        }
        if self.needs_recovery() && !self.recover() {
            return;
        }
        let Some(mut target) = self.target.take() else {
            return;
        };
        // Drain swap-chain waitable signals and defer when visible and still busy so a
        // multi-window tick never blocks on `Present(1, 0)`.
        let Some(immediate) =
            frame_decision(&mut target, self.hwnd, self.shown, &mut self.paint_deferred)
        else {
            self.target = Some(target);
            return;
        };
        let client = self.client_rect();
        let partial = !self.whole && target.can_present_parts();
        self.anims.update(&self.bar, None, now);
        self.sync_bar_swap(now);
        if let Some(f) = &self.flyout {
            self.flyout_anims.update(&f.bar, None, now);
        }
        self.gif_update_anims(now);
        self.delete_ask_update_anims(now);
        if let Some(r) = self.trim.map(|t| t.range).or(self.leaving) {
            let fps = self.fps();
            if !self
                .trim_readouts_cache
                .as_ref()
                .is_some_and(|(cr, cf, _)| *cr == r && *cf == fps)
            {
                self.trim_readouts_cache = Some((r, fps, trim_readouts(r, fps)));
            }
        }
        let areas = if partial {
            merge(&mut self.parts, &client);
            self.parts.as_slice()
        } else {
            std::slice::from_ref(&client)
        };
        let painted = target.begin().and_then(|mut p| {
            for area in areas {
                p.clip(RectF::from(*area), |p| {
                    p.clear([0, 0, 0, 0]);
                    self.paint_scene(p, *area, now);
                });
            }
            p.finish()
        });
        let presented = painted.and_then(|()| match (partial, immediate) {
            (true, _) if areas.is_empty() => Ok(()),
            (true, true) => target.present_parts_immediate(areas),
            (true, false) => target.present_parts(areas),
            (false, true) => target.present_immediate(),
            (false, false) => target.present(),
        });
        self.target = Some(target);
        self.parts.clear();
        self.whole = false;
        if let Err(e) = presented {
            warn!("clip: cannot paint: {e}");
            if self.needs_recovery() {
                self.recover();
            }
        }
    }

    fn paint_scene(&self, p: &mut Painter<'_>, area: Rect, now: Instant) {
        let scale = self.scale;
        let px = |dip: f32| dip_to_px(dip, scale) as f32;
        if snip_render::window::frame_paints_base(self.mica) {
            let base = snip_render::window::mica_base(self.dark);
            p.fill_rect(RectF::from(area), base);
        }
        // The video on its black plate (culled when dirty `area` only touches controls).
        let image = self
            .shown_image
            .and_then(|k| self.images.iter().find(|(key, _)| *key == k))
            .map(|(_, i)| i);
        let first = self.first_image.opacity(now);
        if self.layout.plate.intersect(&area).is_some() {
            let plate = RectF::from(self.layout.plate);
            let playing = self.playing;
            let video = self.video;
            let dest = fit_video(self.layout.plate, video);
            p.clip_round_rect(plate, px(PLATE_RADIUS_DIP), |p| {
                p.fill_rect(plate, [0x00, 0x00, 0x00, 0xff]);
                // The recording's first frame until the player's, which fades in over it.
                if let Some(i) = self
                    .stand_in
                    .as_ref()
                    .filter(|_| stand_in_shows(image.is_some(), first))
                {
                    let src = whole(i.size());
                    p.bitmap(i, src, RectF::from(dest));
                }
                if let Some(i) = image {
                    let src = whole(i.size());
                    let draw = |p: &mut Painter<'_>| {
                        if playing || self.trim_presence.running(now) {
                            p.bitmap_quick(i, src, RectF::from(dest));
                        } else {
                            p.bitmap(i, src, RectF::from(dest));
                        }
                    };
                    if first < 1.0 {
                        p.opacity_within(RectF::from(dest), first, draw);
                    } else {
                        draw(p);
                    }
                }
            });
        }
        // The play mark on the paused video, coming in with the first frame.
        let mark = self.mark.at(now) * first;
        if mark > 0.0 && image.is_some() && self.mark_area().intersect(&area).is_some() {
            paint_play_mark(
                p,
                self.mark_centre(),
                px(MARK_DIP) / 2.0,
                px(MARK_GLYPH_DIP),
                mark,
            );
        }
        // The timeline (culled when dirty `area` only touches the video plate or bar).
        let timeline_rect = self.timeline_area();
        if timeline_rect.intersect(&area).is_some() {
            // The strip shows its range (the last one as it goes), the track the clip's; on the
            // way in or out each fades as the row changes height.
            let strip = self.trim.map(|t| t.range).or(self.leaving);
            let k = self.layout_k;
            let readouts = strip.and_then(|r| {
                self.trim_readouts_cache
                    .as_ref()
                    .filter(|(cr, cf, _)| *cr == r && *cf == self.fps())
                    .map(|(_, _, cached)| {
                        cached
                            .each_ref()
                            .map(|(time, frame)| (time.as_str(), frame.as_str()))
                    })
            });
            // The strip's frames once all of them are there (stack array, zero heap alloc).
            let frames_arr: Option<[&Image; STRIP_CELLS]> =
                if strip.is_some() && self.thumbs.len() == STRIP_CELLS {
                    Some(std::array::from_fn(|i| &self.thumbs[i]))
                } else {
                    None
                };
            let frames: &[&Image] = frames_arr.as_ref().map_or(&[], |a| a.as_slice());
            let view = TimelineView {
                dark: self.dark,
                accent: self.accent,
                scale_percent: scale,
                focus: self.focus,
                frames,
                frames_opacity: self.strip_fade(now),
                readouts,
            };
            let row = self.layout.timeline;
            let around = RectF::from(timeline_rect);
            let track_dip = self.timeline_track.at(now, self.animate);
            let thumb_dip = self.timeline_thumb.at(now, self.animate);
            let handle_ids = [ControlId::TrimStart, ControlId::TrimEnd];
            let handle_looks = [0, 1].map(|i| {
                (
                    self.handle_states[i],
                    self.handle_looks.at(handle_ids[i], now),
                )
            });
            let faded =
                |p: &mut Painter<'_>, opacity: f32, t: &TimelineBar, v: &TimelineView<'_>| {
                    if opacity >= 1.0 {
                        t.paint_smooth(p, v, track_dip, thumb_dip, handle_looks);
                    } else if opacity > 0.0 {
                        p.opacity_within(around, opacity, |p| {
                            t.paint_smooth(p, v, track_dip, thumb_dip, handle_looks);
                        });
                    }
                };
            match strip {
                Some(r) if k < 1.0 => {
                    let track = timeline_bar(row, self.frames.max(1), self.position, None);
                    let plain = TimelineView {
                        frames: &[],
                        readouts: None,
                        ..view
                    };
                    faded(p, 1.0 - k, &track, &plain);
                    let kept = Some((r.first, r.last));
                    let t = timeline_bar(row, self.frames.max(1), self.position, kept);
                    faded(p, k, &t, &view);
                }
                _ => self
                    .timeline
                    .paint_smooth(p, &view, track_dip, thumb_dip, handle_looks),
            }
        }
        // The clip bar, volume flyout, GIF UI, and modal dialogs.
        let need_bar = self.time_area().intersect(&area).is_some();
        let need_flyout = self.flyout.is_some()
            && self
                .flyout_area()
                .is_some_and(|r| r.intersect(&area).is_some());
        let need_gif = self.gif.has_visible_ui();
        let need_delete = self.delete_ask.visible();
        if need_bar || need_flyout || need_gif || need_delete {
            let motion = self.anims.motion(now);
            let look = ClipLook {
                dark: self.dark,
                accent: self.accent,
                focus: self.focus,
                motion: &motion,
                backdrop: &self.backdrop,
                behind: None,
            };
            if need_bar {
                let live_opacity = self.bar_swap.live(now).map_or(1.0, |a| a.opacity);
                let swap_ghost = self.bar_swap.ghost(now);
                let ghost_ref = swap_ghost
                    .as_ref()
                    .map(|(pair, a)| (&pair.0, &pair.1, a.opacity));
                let busy_fade = self.busy_presence.opacity(now).clamp(0.0, 1.0);
                let busy_text = self
                    .bar_state
                    .busy
                    .as_deref()
                    .or(self.busy_ghost.as_deref());
                let mut glyph_fades = [(ControlId::ClipPlay, '\0', 0.0f32); 2];
                let mut glyph_len = 0usize;
                for id in [ControlId::ClipPlay, ControlId::ClipVolume] {
                    if let Some((old, k)) = self.glyphs.at(id, now) {
                        glyph_fades[glyph_len] = (id, old, k);
                        glyph_len += 1;
                    }
                }
                self.bar_state.paint_smooth(
                    p,
                    &self.bar,
                    &look,
                    live_opacity,
                    ghost_ref,
                    busy_fade,
                    busy_text,
                    &glyph_fades[..glyph_len],
                );
            }
            if need_flyout && let Some(f) = &self.flyout {
                let mut m = self.flyout_anims.motion(now);
                set_flyout_motion(&mut m, &self.flyout_presence, now);
                let look = ClipLook { motion: &m, ..look };
                let vol_thumb = self.volume_thumb.at(now, self.animate);
                let mute_fade = self
                    .glyphs
                    .at(ControlId::ClipVolume, now)
                    .map(|(old, k)| (ControlId::ClipMute, old, k));
                f.paint_smooth(p, &look, vol_thumb, mute_fade);
            }
            if need_gif {
                self.paint_gif_panel(p, &look, now);
            }
            // The toast, over the plate.
            if let Some(t) = self.toast_shown(now)
                && t.area().intersect(&area).is_some()
            {
                self.paint_toast(p, &t, now);
            }
            if need_gif {
                self.paint_gif_dialog(p, &look, now);
            }
            if need_delete {
                self.paint_delete_ask(p, &look, now);
            }
        } else if let Some(t) = self.toast_shown(now)
            && t.area().intersect(&area).is_some()
        {
            self.paint_toast(p, &t, now);
        }
    }
}

/// Clip and merge in place. The first `n` entries are the output so far, always
/// fitting in the prefix already read. Swap-remove within that prefix only.
pub(super) fn merge(parts: &mut Vec<Rect>, client: &Rect) {
    let mut n = 0;
    for next in 0..parts.len() {
        let Some(mut r) = parts[next].intersect(client) else {
            continue;
        };
        while let Some(i) = parts[..n].iter().position(|o| o.intersect(&r).is_some()) {
            r = r.union(&parts[i]);
            n -= 1;
            parts[i] = parts[n];
        }
        parts[n] = r;
        n += 1;
    }
    parts.truncate(n);
}
