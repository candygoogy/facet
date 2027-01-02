//! Where everything is, size, scale and theme.

use super::*;

/// Where the window's parts are, client pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipLayout {
    /// The video's black plate.
    pub plate: Rect,
    /// The timeline's track (its row's height; the thumb overhangs its ends).
    pub timeline: Rect,
    /// The clip bar's row.
    pub bar: Rect,
}

/// The layout of a client area `client` at `scale` percent: the plate at the top, the
/// timeline, the clip bar at the bottom, all inside the padding.
pub fn clip_layout(client: Size, scale: u32) -> ClipLayout {
    clip_layout_for(client, scale, 0.0)
}

/// [`clip_layout`] on its way to trim mode's (`k`, 0.0 to 1.0): the trim strip in the
/// timeline's place, taller, with room above it for its readouts and at its sides for its
/// handles. Each part moves from the one layout to the other with `k`.
pub fn clip_layout_for(client: Size, scale: u32, k: f32) -> ClipLayout {
    let px = |dip: f32| dip_to_px(dip, scale);
    let k = k.clamp(0.0, 1.0);
    let mix = |from: f32, to: f32| from + (to - from) * k;
    let (w, h) = (client.w as i32, client.h as i32);
    let pad = px(PAD_DIP);
    let right = (w - pad).max(pad);
    let bar_bottom = (h - px(BOTTOM_DIP)).max(pad);
    let bar_top = bar_bottom - px(CLIP_ROW_DIP);
    let timeline_bottom = bar_top - px(mix(0.0, STRIP_BELOW_DIP));
    let timeline_top = timeline_bottom - px(mix(TIMELINE_DIP, STRIP_DIP));
    let plate_bottom = timeline_top - px(mix(TIMELINE_GAP_DIP, READOUT_ROOM_DIP));
    let inset = px(mix(TRACK_INSET_DIP, HANDLE_DIP));
    let plate_bottom = plate_bottom.max(pad);
    ClipLayout {
        plate: Rect {
            left: pad,
            top: pad,
            right,
            bottom: plate_bottom,
        },
        timeline: Rect {
            left: pad + inset,
            top: timeline_top,
            right: (right - inset).max(pad + inset),
            bottom: timeline_bottom,
        },
        bar: Rect {
            left: pad,
            top: bar_top,
            right,
            bottom: bar_bottom,
        },
    }
}

/// The video `video` fitted inside `plate`, its aspect kept, centred, on whole pixels.
pub(crate) fn fit_video(plate: Rect, video: Size) -> Rect {
    let (pw, ph) = (plate.width() as f32, plate.height() as f32);
    if video.w == 0 || video.h == 0 || pw <= 0.0 || ph <= 0.0 {
        return plate;
    }
    let k = (pw / video.w as f32).min(ph / video.h as f32);
    let (w, h) = (
        (video.w as f32 * k).round() as i32,
        (video.h as f32 * k).round() as i32,
    );
    let left = plate.left + (plate.width() as i32 - w) / 2;
    let top = plate.top + (plate.height() as i32 - h) / 2;
    Rect {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

/// The client area for a video `video` on a work area `work` at `scale` percent: the video
/// at one pixel per pixel, smaller to fit [`SCREEN_SHARE`] of the work area, never under
/// [`MIN_CLIENT_DIP`].
pub(crate) fn client_for(video: Size, work: Size, scale: u32) -> Size {
    let px = |dip: f32| dip_to_px(dip, scale) as f32;
    let chrome_w = 2.0 * px(PAD_DIP);
    let chrome_h =
        px(PAD_DIP) + px(TIMELINE_GAP_DIP) + px(TIMELINE_DIP) + px(CLIP_ROW_DIP) + px(BOTTOM_DIP);
    let room_w = (work.w as f32 * SCREEN_SHARE - chrome_w).max(1.0);
    let room_h = (work.h as f32 * SCREEN_SHARE - px(TITLE_DIP) - chrome_h).max(1.0);
    let (vw, vh) = (video.w.max(1) as f32, video.h.max(1) as f32);
    let k = (room_w / vw).min(room_h / vh).min(1.0);
    Size {
        w: ((vw * k + chrome_w).round() as u32).max(px(MIN_CLIENT_DIP.0) as u32),
        h: ((vh * k + chrome_h).round() as u32).max(px(MIN_CLIENT_DIP.1) as u32),
    }
}

impl State {
    pub(super) fn timeline_area(&self) -> Rect {
        if self.trim.is_some() || self.layout_k > 0.0 {
            // The strip, its handles (and their focus rings), its readouts, its playhead.
            let t = self.layout.timeline;
            let side = self.px(HANDLE_DIP + 2.0);
            return Rect {
                left: t.left - side,
                top: t.top - self.px(READOUT_ROOM_DIP),
                right: t.right + side,
                bottom: t.bottom + self.px(STRIP_BELOW_DIP),
            };
        }
        let reach = self.px(TRACK_INSET_DIP + 2.0);
        Rect {
            left: self.layout.timeline.left - reach,
            top: self.layout.timeline.top,
            right: self.layout.timeline.right + reach,
            bottom: self.layout.timeline.bottom,
        }
    }

    pub(super) fn time_area(&self) -> Rect {
        self.layout.bar.grow(self.px(2.0))
    }

    pub(super) fn mark_area(&self) -> Rect {
        let c = self.mark_centre();
        let r = self.px(MARK_DIP / 2.0) + 2;
        Rect {
            left: c.x as i32 - r,
            top: c.y as i32 - r,
            right: c.x as i32 + r,
            bottom: c.y as i32 + r,
        }
    }

    pub(super) fn mark_centre(&self) -> PointF {
        let v = fit_video(self.layout.plate, self.video);
        PointF {
            x: (v.left + v.right) as f32 / 2.0,
            y: (v.top + v.bottom) as f32 / 2.0,
        }
    }

    pub(super) fn flyout_area(&self) -> Option<Rect> {
        self.flyout
            .as_ref()
            .map(|f| f.bar.rect.grow(self.px(SHADOW_DIP)))
    }

    /// Everything placed again (a new size, scale or clip).
    pub(super) fn relayout(&mut self) {
        self.layout = clip_layout_for(self.client, self.scale, self.layout_k);
        self.timeline = self.timeline_at(self.position);
        self.bar_state.position_ms = self.ms_of(self.position);
        self.relayout_bar();
        self.relayout_flyout();
        self.relayout_gif();
        self.relayout_delete_ask();
        self.whole = true;
    }

    /// One frame of the trim layout transition (`layout_k` moving): `layout.bar` never moves,
    /// so skip rebuilding the clip bar.
    pub(super) fn relayout_trim_step(&mut self) {
        self.layout = clip_layout_for(self.client, self.scale, self.layout_k);
        self.timeline = self.timeline_at(self.position);
        if self.gif.panel.is_some() {
            self.relayout_gif();
        }
        self.whole = true;
    }

    /// The clip bar placed again for its state, its buttons' looks kept.
    pub(super) fn relayout_bar(&mut self) {
        self.bar_state.playing = self.playing || self.play_queued;
        self.bar_state.muted = self.muted;
        let mut bar =
            clip_bar(self.layout.bar, self.scale, &self.bar_state).with_states_of(&self.bar);
        hold(&mut bar, HELD_WHILE_PREPARING, self.preparing());
        hold(&mut bar, &[ControlId::ClipDelete], self.delete_disabled());
        file_actions(
            &mut bar,
            self.external.is_some(),
            self.player.is_some(),
            self.share_ready(),
        );
        if self.trim.is_some() && too_short_to_trim(self.frames, self.fps()) {
            hold(&mut bar, &[ControlId::TrimApply], true);
        }
        bar.hover(self.pointer.filter(|_| !self.flyout_open()));
        if let Some(id) = self.pressed {
            mark_pressed(&mut bar, id, false);
        }
        self.bar = bar;
        self.parts.push(self.time_area());
    }

    pub(super) fn relayout_flyout(&mut self) {
        if self.flyout.is_none() {
            return;
        }
        let Some(button) = self.control_rect(ControlId::ClipVolume) else {
            return;
        };
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
        let mut f = volume_flyout(button, self.scale, self.volume, self.muted);
        if let Some(old) = &self.flyout {
            f.bar = f.bar.with_states_of(&old.bar);
        }
        f.bar.hover(self.pointer);
        self.flyout = Some(f);
        if let Some(r) = self.flyout_area() {
            self.parts.push(r);
        }
    }

    /// Whether the volume flyout is open (not closing).
    pub(super) fn flyout_open(&self) -> bool {
        self.flyout.is_some() && self.flyout_presence.shown()
    }

    pub(super) fn control_rect(&self, id: ControlId) -> Option<Rect> {
        self.bar
            .controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.rect)
    }

    pub(super) fn resized(&mut self) {
        let size = frame_client_size(self.hwnd.0 as isize);
        if size.w == 0 || size.h == 0 || size == self.client {
            return;
        }
        self.client = size;
        if let Some(t) = self.target.as_mut()
            && let Err(e) = t.resize(size)
        {
            warn!("clip: cannot resize the swap chain: {e}");
        }
        self.relayout();
        if self.shown {
            // Painted at once, so a drag of the window's edge shows each size.
            self.paint(Instant::now());
        }
    }

    pub(super) fn rescaled(&mut self) {
        self.scale = frame_scale(self.hwnd.0 as isize);
        self.client = Size { w: 0, h: 0 };
        self.resized();
        if let Some(t) = &mut self.toast {
            t.measured = measured(&self.renderer, &t.text, self.scale);
            t.replacing = None;
        }
        self.invalidate_tip();
    }

    /// Windows' "Animation effects" is `on` (read again when a setting changed): turned
    /// off, everything that moves is where it was going at once and nothing asks for
    /// frames; turned on, nothing replays.
    pub(super) fn animations_changed(&mut self, on: bool) {
        if on == self.animate {
            return;
        }
        self.animate = on;
        if !on {
            self.mark = HintOpacity {
                from: self.mark.to,
                to: self.mark.to,
                since: Instant::now(),
            };
        }
        self.glyphs.set_enabled(on);
        self.handle_looks.set_enabled(on);
        self.first_image.set_enabled(on);
        self.strip_presence.set_enabled(on);
        self.anims.set_enabled(on);
        self.bar_swap.set_enabled(on);
        self.busy_presence.set_enabled(on);
        self.flyout_presence.set_enabled(on);
        self.flyout_anims.set_enabled(on);
        self.tip_presence.set_enabled(on);
        self.trim_presence.set_enabled(on);
        self.gif.set_enabled(on);
        self.delete_ask.set_enabled(on);
        self.whole = true;
    }

    pub(super) fn theme_changed(&mut self) {
        self.dark = snip_win::is_dark_mode();
        self.accent = snip_render::contrast::accent_for_theme(self.dark);
        self.mica = mica_or_solid(self.hwnd.0 as isize, self.dark);
        self.invalidate_tip();
        self.whole = true;
    }
}
