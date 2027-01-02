//! The loop, toast and tooltip.

use super::*;

/// A message showing as the window's toast.
pub(super) struct ShownToast {
    pub(super) since: Instant,
    kind: ToastKind,
    pub(super) text: String,
    pub(super) measured: (ToastText, u32),
    /// The one it took the place of, while its content cross-fades into this one's.
    pub(super) replacing: Option<ReplacedToast>,
}

/// What a toast that another took the place of said, and when that was
/// ([`bar_toast_replaced`]).
pub(super) struct ReplacedToast {
    kind: ToastKind,
    text: String,
    measured: (ToastText, u32),
    at: Instant,
}

impl State {
    pub(super) fn turn(&mut self, now: Instant) {
        while let Ok(d) = self.rx.try_recv() {
            match d {
                Done::Remuxing => {
                    self.set_busy(Some(PREPARING.to_owned()), now);
                    self.relayout_bar();
                    self.show_window();
                }
                Done::Loaded(r, resume, generation) => self.loaded(r, resume, generation, now),
                Done::Copied(Ok(())) => self.show_toast(ToastKind::Done, COPIED),
                Done::Copied(Err(ClipError::Newer)) => {}
                Done::Copied(Err(_)) => self.show_toast(ToastKind::Problem, COPY_FAILED),
                Done::Missing => self.show_toast(ToastKind::Problem, OPEN_FAILED),
                Done::ShareRead => {
                    self.share_reads -= 1;
                    self.relayout_bar();
                }
                Done::Saved(result) => {
                    self.saving = false;
                    self.relayout_bar();
                    match result {
                        Some(true) => self.show_toast(ToastKind::Done, SAVED),
                        Some(false) => self.show_toast(ToastKind::Problem, SAVE_FAILED),
                        None => {}
                    }
                }
                Done::Folder(true) => {}
                Done::Folder(false) => self.show_toast(ToastKind::Problem, FOLDER_FAILED),
                Done::Deleted(end, resume) => self.deleted(end, resume, now),
                Done::StripLoaded(r, generation, path) => self.strip_loaded(r, generation, &path),
                Done::TrimProgress(id, percent) => self.trim_percent(id, percent, now),
                Done::Trimmed(id, end) => self.trimmed(id, end, now),
                Done::GifEstimated(id, sizes) => self.gif_estimated(id, sizes, now),
                Done::GifProgress(id, percent) => self.gif_progress(id, percent, now),
                Done::GifEnded(id, end) => self.gif_ended(id, end, now),
            }
        }
        if !self.shown && !self.ahead && now >= self.opened + SHOW_ANYWAY {
            self.show_window();
        }
    }

    pub(super) fn bar_moving(&self, now: Instant) -> bool {
        self.anims.running(now)
            || self.bar_swap.running(now)
            || self.busy_presence.running(now)
            || self.glyphs.running(now)
    }

    pub(super) fn flyout_moving(&self, now: Instant) -> bool {
        self.flyout_presence.running(now)
            || self.flyout_anims.running(now)
            || self.volume_thumb.running(now, self.animate)
            || (self.flyout.is_some() && self.glyphs.at(ControlId::ClipVolume, now).is_some())
    }

    pub(super) fn timeline_moving(&self, now: Instant) -> bool {
        self.timeline_track.running(now, self.animate)
            || self.timeline_thumb.running(now, self.animate)
            || self.handle_looks.running(now)
    }

    pub(super) fn needs_frame(&self, now: Instant) -> bool {
        if self.closed {
            return false;
        }
        if !self.shown {
            // Waiting for the first frame (woken by `Player::set_wake`), or showing the stand-in.
            return self.player.as_ref().is_some_and(Player::has_update)
                || self.stand_in_due.is_some();
        }
        let toast_moves = self.toast.as_ref().is_some_and(|t| {
            let age = now.saturating_duration_since(t.since);
            let hold = t.kind.hold();
            toast_moving(age, hold, None, self.animate)
                || age >= toast_gone(hold, None, self.animate)
                || t.replacing.is_some()
        });
        self.whole
            || !self.parts.is_empty()
            || self.open_trace.due().is_some_and(|t| now >= t)
            || self.player.as_ref().is_some_and(Player::has_update)
            || self.strip_fading(now)
            || trim_progress(&self.trim_presence, now) != self.layout_k
            || self.bar_moving(now)
            || self.flyout_moving(now)
            || self.timeline_moving(now)
            || (self.animate && !self.mark.done(now))
            || self.first_image.running(now)
            || self.moving.image
            || self.moving.bar
            || self.moving.flyout
            || self.moving.timeline
            || self.moving.mark
            || self.moving.strip
            || self.moving.toast
            || self.tip.as_ref().is_some_and(|(_, tip)| {
                fade_due(tip.shown(), tip.whole(), &[&self.tip_presence], now)
            })
            || self.tip_stale
            || self.tip_due(now)
            || self.tip_dirty
            || toast_moves
            || self.gif.moving(now, self.animate)
            || self.delete_ask.moving(now)
    }

    pub(super) fn next_due(&self, now: Instant) -> Option<Instant> {
        if self.closed {
            return None;
        }
        let show = (!self.shown && !self.ahead).then_some(self.opened + SHOW_ANYWAY);
        let toast = self.toast.as_ref().map(|t| {
            let leaves = t.since + toast_leaves(t.kind.hold(), None, self.animate);
            if now < leaves {
                leaves
            } else {
                t.since + toast_gone(t.kind.hold(), None, self.animate)
            }
        });
        let tip = self
            .rest
            .filter(|_| !self.tip_presence.shown())
            .map(|(_, t)| t + self.hover_time);
        [show, toast, tip, self.open_trace.due()]
            .into_iter()
            .flatten()
            .min()
    }

    pub(super) fn frame(&mut self, now: Instant) {
        if self.closed {
            return;
        }
        if let Some((texture, duration_ms)) = self.stand_in_due.take() {
            self.show_stand_in(&texture, duration_ms);
            return;
        }
        if let Some((frames, gap)) = self.open_trace.frame(now) {
            info!(
                frames,
                longest_gap_ms = gap.as_secs_f64() * 1000.0,
                playable = self.player.is_some(),
                "clip: open traced"
            );
        }
        self.take_frame(now);
        self.follow_player(now);
        // Trim mode's strip coming or going: the plate gives way while the clip bar stays put.
        let k = trim_progress(&self.trim_presence, now);
        if k != self.layout_k {
            self.layout_k = k;
            if k <= 0.0 {
                self.leaving = None;
            }
            self.relayout_trim_step();
        }
        if !self.shown && self.shown_image.is_some() {
            self.show_window();
            return;
        }
        // Each motion group repaints while running and once more on the frame it settles.
        let bar_moves = self.bar_moving(now);
        let flyout_moves = self.flyout_moving(now);
        let timeline_moves = self.timeline_moving(now);
        let mark_moves = self.animate && !self.mark.done(now);
        let image_moves = self.first_image.running(now);
        let strip_moves = self.strip_fading(now);
        if image_moves || self.moving.image {
            self.parts.push(self.layout.plate);
        }
        if !image_moves && self.first_image.shown() && self.shown_image.is_some() {
            // The player's frame is in whole: the stand-in under it goes.
            self.stand_in = None;
        }
        if bar_moves || self.moving.bar {
            self.parts.push(self.time_area());
        }
        if (flyout_moves || self.moving.flyout)
            && let Some(r) = self.flyout_area()
        {
            self.parts.push(r);
        }
        if timeline_moves || self.moving.timeline {
            self.parts.push(self.timeline_area());
        }
        if mark_moves || self.moving.mark {
            self.parts.push(self.mark_area());
        }
        if strip_moves || self.moving.strip {
            self.parts.push(self.timeline_area());
        }
        self.moving = Moving {
            bar: bar_moves,
            flyout: flyout_moves,
            timeline: timeline_moves,
            mark: mark_moves,
            image: image_moves,
            strip: strip_moves,
            // [`State::toast_frame`]'s own.
            toast: self.moving.toast,
        };
        if !self.busy_presence.shown() && !self.busy_presence.running(now) {
            self.busy_ghost = None;
        }
        if !self.flyout_presence.shown() && self.flyout.is_some() {
            if let Some(r) = self.flyout_area() {
                self.parts.push(r);
            }
            if !self.flyout_presence.running(now) {
                self.flyout = None;
            }
        }
        self.gif_frame(now);
        self.delete_ask_frame(now);
        self.toast_frame(now);
        self.tip_frame(now);
        if self.shown {
            self.paint(now);
        }
    }

    /// Shows `text` as the toast. One still showing gives its place to it as the toast
    /// window's does: no second entrance, the content cross-fades ([`bar_toast_replaced`]).
    pub(super) fn show_toast(&mut self, kind: ToastKind, text: &str) {
        let now = Instant::now();
        if let Some(t) = self.toast_shown(now) {
            self.parts.push(t.area());
        }
        let old = self.toast.take();
        let kept = old.as_ref().and_then(|t| {
            bar_toast_replaced(
                now.saturating_duration_since(t.since),
                t.kind.hold(),
                None,
                self.animate,
            )
        });
        let (since, replacing) = match (kept, old) {
            (Some(d), Some(o)) => (
                now.checked_sub(d).unwrap_or(now),
                Some(ReplacedToast {
                    kind: o.kind,
                    text: o.text,
                    measured: o.measured,
                    at: now,
                }),
            ),
            _ => (now, None),
        };
        self.toast = Some(ShownToast {
            since,
            kind,
            text: text.to_owned(),
            measured: measured(&self.renderer, text, self.scale),
            replacing,
        });
        if let Some(t) = self.toast_shown(now) {
            self.parts.push(t.area());
        }
    }

    /// Where the toast stands: under the plate's top edge.
    fn toast_anchor(&self) -> ToastAnchor {
        let plate = self.layout.plate;
        ToastAnchor {
            bar: Rect {
                left: plate.left,
                top: 0,
                right: plate.right,
                bottom: plate.top + self.px(TOAST_INSET_DIP),
            },
            side: ToastSide::Below,
        }
    }

    /// The toast the one showing took the place of, at rest where it stood, and how far its
    /// content has cross-faded into the new one's (1.0 once over).
    fn toast_replacing(&self, now: Instant) -> Option<(BarToast<'_>, f32)> {
        let r = self.toast.as_ref()?.replacing.as_ref()?;
        let k = replace_progress(r.at, now);
        let anchor = self.toast_anchor();
        let (text, at) = r.measured;
        let toast = BarToast {
            message: ToastMessage {
                kind: r.kind,
                text: &r.text,
            },
            anchor,
            rest: bar_toast_rect(
                anchor,
                self.layout.plate,
                self.scale,
                text.rescaled(at, self.scale),
            ),
            offset: 0,
            opacity: 255,
            scale: self.scale,
        };
        Some((toast, k))
    }

    /// Paints the toast showing at `now` (`t`), cross-fading from the one it replaced.
    pub(super) fn paint_toast(&self, p: &mut Painter<'_>, t: &BarToast<'_>, now: Instant) {
        match self.toast_replacing(now).filter(|(_, k)| *k < 1.0) {
            Some((from, k)) => {
                paint_bar_toast_replacing(p, &from, t, k, self.dark, &self.toast_backdrop);
            }
            None => paint_bar_toast(p, t, self.dark, &self.toast_backdrop, None),
        }
    }

    pub(super) fn toast_shown(&self, now: Instant) -> Option<BarToast<'_>> {
        let t = self.toast.as_ref()?;
        self.toast_at(t, now.saturating_duration_since(t.since), self.animate)
    }

    fn toast_at<'a>(
        &self,
        t: &'a ShownToast,
        age: Duration,
        animate: bool,
    ) -> Option<BarToast<'a>> {
        let plate = self.layout.plate;
        let anchor = self.toast_anchor();
        let (text, at) = t.measured;
        bar_toast(
            anchor,
            ToastMessage {
                kind: t.kind,
                text: &t.text,
            },
            text.rescaled(at, self.scale),
            plate,
            self.scale,
            age,
            None,
            animate,
        )
    }

    /// A toast that moves repaints its area, and once more where it came to rest; one that
    /// has gone, a last time.
    pub(super) fn toast_frame(&mut self, now: Instant) {
        let moved = std::mem::take(&mut self.moving.toast);
        let Some(t) = &self.toast else {
            return;
        };
        let (since, hold) = (now.saturating_duration_since(t.since), t.kind.hold());
        let moves = toast_moving(since, hold, None, self.animate);
        let area = self.toast_shown(now).map(|t| t.area());
        match area {
            None => {
                // Gone: its last place repaints without it.
                let last = self.toast_rest_area();
                self.toast = None;
                if let Some(r) = last {
                    self.parts.push(r);
                }
            }
            Some(r) => {
                // While the content cross-fades, the old one's place too (it may be wider);
                // once over, a last time without it.
                let replacing = self.toast_replacing(now).map(|(from, k)| (from.area(), k));
                if let Some((old, k)) = replacing {
                    self.parts.push(r);
                    self.parts.push(old);
                    if k >= 1.0
                        && let Some(t) = &mut self.toast
                    {
                        t.replacing = None;
                    }
                } else if moves || moved {
                    self.parts.push(r);
                }
                self.moving.toast = moves;
            }
        }
    }

    /// Where the toast showing rests, shadow included.
    fn toast_rest_area(&self) -> Option<Rect> {
        Some(
            self.toast_at(self.toast.as_ref()?, Duration::ZERO, false)?
                .at_rest()
                .area(),
        )
    }

    pub(super) fn rest_on(&mut self, id: Option<ControlId>, now: Instant) {
        if self.rest.map(|(r, _)| r) == id {
            if id.is_none() {
                self.tip_warm = None;
            }
            return;
        }
        if let Some(new_id) = id
            && self.tip_warm.is_some()
        {
            // Warm handoff: swap the tooltip on the next display frame without hover delay
            // or a fade-out/fade-in blink.
            self.rest = Some((new_id, now));
            self.tip_dirty = true;
            return;
        }
        self.rest = id.map(|id| (id, now));
        self.tip_dirty = false;
        if id.is_none() {
            self.tip_warm = None;
        }
        self.tip_presence.set(false, now);
    }

    pub(super) fn tip_due(&self, now: Instant) -> bool {
        self.rest
            .is_some_and(|(_, t)| !self.tip_presence.shown() && now >= t + self.hover_time)
    }

    pub(super) fn invalidate_tip(&mut self) {
        self.tip = None;
        self.tip_shown = None;
        self.tip_stale = false;
        self.tip_backdrop = Backdrop::new(0.0);
        if self.tip_presence.shown() && self.rest.is_some() {
            self.tip_dirty = true;
        }
    }

    /// The tooltip: shown once the pointer has rested on a button for the hover time (or at
    /// once on a warm bar), in a layer of its own over the window, faded in and out.
    pub(super) fn tip_frame(&mut self, now: Instant) {
        let want = std::mem::take(&mut self.tip_dirty) || self.tip_due(now);
        if want
            && let Some((id, _)) = self.rest
            && let Err(e) = self.show_tip(id, now)
        {
            warn!("clip: tooltip: {e}");
            self.tip = None;
            self.tip_shown = None;
            self.tip_stale = false;
        }
        let opacity = self.tip_presence.opacity(now);
        if let Some(tip) = self.tip.as_mut()
            && let Err(e) = crate::layer::show_tooltip_layer(
                tip,
                &mut self.tip_stale,
                opacity,
                self.dark,
                self.scale,
                &self.tip_backdrop,
            )
        {
            warn!("clip: tooltip: {e}");
            self.tip = None;
            self.tip_shown = None;
            self.tip_stale = false;
        }
    }

    fn show_tip(&mut self, id: ControlId, now: Instant) -> Result<(), WinError> {
        let mut origin = POINT::default();
        // SAFETY: our window; `origin` is a live local.
        let _ = unsafe { ClientToScreen(self.hwnd, &mut origin) };
        let (t, warm_area) = if id == ControlId::ClipTimeline {
            // The time of the frame a click under the pointer seeks to.
            let tip = self.pointer.map(|p| {
                let row = self.layout.timeline.translate(origin.x, origin.y);
                let bounds = cursor_work_area().map_or(row, |(w, _)| w);
                let ms = self.ms_of(self.scrub_frame(p.x));
                timeline_tooltip(row, p.x + origin.x, ms, self.scale, bounds)
            });
            (tip, self.timeline_area())
        } else if is_handle(id) {
            // Over the handle and its readout.
            let tip = self.timeline.handles(self.scale).map(|(start, end)| {
                let (r, text) = if id == ControlId::TrimStart {
                    (start, START_HANDLE)
                } else {
                    (end, END_HANDLE)
                };
                let r = r.translate(origin.x, origin.y);
                let bounds = cursor_work_area().map_or(r, |(w, _)| w);
                let above = (r.top - self.px(READOUT_ROOM_DIP), r.bottom);
                tooltip_above(text, (r.left + r.right) / 2, above, self.scale, bounds)
            });
            (tip, self.timeline_area())
        } else {
            let (bar, area) = match self
                .flyout
                .as_ref()
                .filter(|_| self.flyout_presence.shown())
            {
                Some(f) => (&f.bar, f.bar.rect),
                None => (&self.bar, self.layout.bar),
            };
            let screen_bar = bar.translate(origin.x, origin.y);
            let bounds = cursor_work_area().map_or(screen_bar.rect, |(w, _)| w);
            (tooltip_for(&screen_bar, id, bounds), area)
        };
        let Some(t) = t else {
            self.rest = None;
            return Ok(());
        };
        self.tip_warm = Some(warm_area);
        if self.tip.is_some() && self.tip_shown.as_ref() == Some(&t) {
            self.tip_presence.set(true, now);
            return Ok(());
        }
        let (local, layer) = crate::layer::tooltip_layer(
            &self.renderer,
            self.tip.take().map(|(_, layer)| layer),
            &t,
            self.dark,
            self.scale,
            &self.tip_backdrop,
        )?;
        #[cfg(test)]
        let mut layer = layer;
        #[cfg(test)]
        {
            layer.show_window = self.tip_show;
            layer.present_immediate = true;
        }
        self.tip = Some((local, layer));
        self.tip_shown = Some(t);
        self.tip_stale = false;
        self.tip_presence.set(true, now);
        Ok(())
    }
}
