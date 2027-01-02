//! When a frame is painted and how it reaches the screen.

use super::*;

/// The editors' own renderer ([`RENDERER`]), made now if there is none.
pub(super) fn own_renderer() -> Result<Rc<Renderer>, WinError> {
    RENDERER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(r) = slot.as_ref() {
            return Ok(Rc::clone(r));
        }
        let r = Rc::new(Renderer::new(Backend::Hardware)?);
        *slot = Some(Rc::clone(&r));
        Ok(r)
    })
}

/// Scan text's highlights as [`Shown`] tells them apart.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WordsShown {
    /// [`ScanState::revision`].
    revision: u64,
    /// The words, by [`WordLines::id`].
    lines: u64,
    /// Where the read part's top-left lies, in picture pixels.
    origin: Point,
    selected: Option<(WordIndex, WordIndex)>,
    hovered: Option<WordIndex>,
}

/// What shows besides the picture and its drawing, compared between frames to find what
/// to repaint: each part by a hash of all it shows and where it paints, so a message costs
/// no copy of the toolbar, the flyout, the tooltip or the magnifier's pixels.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Shown {
    pub(super) bar: Option<Print>,
    /// With a hash of its kind and place: a flyout of another kind, or one moved, opens.
    flyout: Option<(Print, u64)>,
    pinned_format: Option<Print>,
    tooltip: Option<Print>,
    /// The zoom chip.
    zoom_chip: Option<Print>,
    magnifier: Option<Print>,
    crop: Option<Rect>,
    /// The toast under the command row.
    toast: Option<Print>,
    /// Scan text's highlights, while they show.
    words: Option<WordsShown>,
    /// Scan text's QR chips with the button hovered, and where they paint.
    chips: Option<Print>,
    /// The colour picker's bar (with its menu, while open, and the focus), and whether its
    /// menu is open.
    picker: Option<(Print, bool)>,
}

/// A part of [`Shown`]: a hash of what it shows, and where it paints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Print {
    pub(super) hash: u64,
    rect: Rect,
}

fn print_of(what: &impl std::hash::Hash, rect: Rect) -> Print {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    what.hash(&mut h);
    Print {
        hash: h.finish(),
        rect,
    }
}

impl State {
    pub(super) fn shown_now(&self) -> Shown {
        Shown {
            bar: self
                .markup
                .shown_toolbar()
                .map(|b| print_of(&(b, self.row_focus), b.rect)),
            pinned_format: self.markup.pinned_format().map(|f| print_of(f, f.rect)),
            flyout: self.markup.flyout.as_ref().map(|f| {
                // Which flyout and where: one that only shows something else (a new pick,
                // a switch turned, another shape) has not opened again.
                let which = (std::mem::discriminant(&f.kind), f.rect.left, f.rect.top);
                (
                    print_of(&(f, self.flyout_focus), f.rect),
                    print_of(&which, f.rect).hash,
                )
            }),
            tooltip: self.tooltip.as_ref().map(|t| print_of(t, t.rect)),
            zoom_chip: self.zoom_chip.as_ref().map(|t| print_of(t, t.rect)),
            magnifier: self
                .magnifier
                .as_ref()
                .map(|(m, cells)| print_of(&(m, &cells.size, &cells.bgra), m.area())),
            crop: self.crop_on_screen(),
            toast: self.toast_shown().map(|t| print_of(&t, t.area())),
            words: self.shown_words().map(|(_, lines, origin)| WordsShown {
                revision: self.scan.shared.revision,
                lines: lines.id(),
                origin,
                selected: self.scan.shared.selected,
                hovered: self.scan.shared.hovered,
            }),
            chips: self.chips_print(),
            picker: self
                .picker
                .as_ref()
                .zip(self.picker_area())
                .map(|(k, area)| (print_of(&(&k.bar, k.focus), area), k.bar.menu_open())),
        }
    }

    /// The chips that show, with the button hovered, and where they paint (shadows
    /// included); `None` without any.
    pub(super) fn chips_print(&self) -> Option<Print> {
        let chips = self.shown_chips();
        let reach = self.px(SHADOW_REACH_DIP);
        let area = chips
            .iter()
            .map(|c| c.rect.grow(reach))
            .reduce(|a, b| a.union(&b))?;
        Some(print_of(&(chips, self.scan.shared.chip_hover), area))
    }

    /// Where Scan text's highlights changed from `a` to `b`, in window pixels: when only
    /// the selection changed, the lines it changed ([`WordLines::changed`]); otherwise the
    /// whole canvas, as they lie on the picture, under its drawing. A zoom or a scroll
    /// repaints the canvas by itself ([`State::set_view`]).
    fn words_parts(&self, a: Option<WordsShown>, b: Option<WordsShown>) -> Vec<Rect> {
        let canvas = self.canvas();
        if let (Some(a), Some(b), Some((_, lines, origin))) = (a, b, self.shown_words())
            && a.lines == b.lines
            && a.origin == b.origin
            && lines.id() == b.lines
            && origin == b.origin
        {
            let place = self.words_view(origin);
            return lines
                .changed(a.selected, b.selected, a.hovered, b.hovered)
                .into_iter()
                .filter_map(|band| {
                    place
                        .to_target(band)
                        .grow(TEXT_LAYER_REACH_PX)
                        .intersect(&canvas)
                })
                .collect();
        }
        vec![canvas]
    }

    /// From the pixels of the part read, whose top-left lies at `origin` of the picture, to
    /// window pixels.
    pub(super) fn words_view(&self, origin: Point) -> ViewTransform {
        let view = self.view();
        ViewTransform {
            scale: view.scale,
            offset: PointF {
                x: view.offset.x + origin.x as f32 * view.scale,
                y: view.offset.y + origin.y as f32 * view.scale,
            },
        }
    }

    /// Now, for the VRR pacer's input and present times: the real clock, or in a test the
    /// time it set, so pacing tests don't depend on how fast the machine runs them.
    fn pacer_now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.pacer_clock {
            return now;
        }
        Instant::now()
    }

    /// Now, for a frame's motion (what fades, and whether the next frame is needed). One time
    /// for the whole of a frame: were it read again to decide whether another is needed, a
    /// motion ending between the two would stop at a frame that fell short of its end.
    /// Outside a frame the real clock, or in a test the time it set, so a fade's tests don't
    /// depend on how fast the machine paints.
    pub(super) fn frame_now(&self) -> Instant {
        #[cfg(test)]
        if let Some(now) = self.frame_clock {
            return now;
        }
        self.frame_time.unwrap_or_else(Instant::now)
    }

    /// Collects what changed since the last frame and paints it now if the display can
    /// take a frame, else when it can ([`Editor::on_frame`]).
    pub(super) fn schedule(&mut self) {
        // With no target there is no frame signal to wait for. Retry
        // before deciding whether painting can be deferred.
        if let Some((after, _)) = self.recover_after {
            if !self.closed && !self.closing && self.frame_now() >= after && self.recover() {
                self.paint_logged(false);
            }
            return;
        }
        let driven = self.driven();
        let in_hand = self.frame_in_hand;
        if self.show && self.pacer.is_vrr_active() {
            self.pacer.ensure_nominal(self.hwnd);
            let now = self.pacer_now();
            if self.pacer.needs_idle_recheck(now) {
                let comp = self.sample_for_recheck();
                self.pacer
                    .finish_idle_recheck(now, comp, vblank_guard::qpc_freq());
            } else if driven && self.pacer.needs_active_recheck(now) {
                let (swap, comp) = self.sample_for_active_recheck();
                self.pacer
                    .finish_active_recheck(now, swap, comp, vblank_guard::qpc_freq());
            }
            if self.pacer.input_immediate_due(now) {
                self.pacer.disarm_cooldown();
                self.schedule_pending = false;
                self.collect_changes();
                if !self.whole && self.parts.is_empty() {
                    self.deferred = false;
                    return;
                }
                self.present_immediate_next = true;
                if self.trace.is_some() {
                    self.trace_trigger = EditorTrigger::Input;
                    self.trace_woke_qpc = Some(vblank_guard::qpc_now());
                }
                self.paint_logged(false);
                return;
            }
            if driven
                && self.pacer.is_vrr_active()
                && self.last.is_some()
                && self.pacer.arm_drag_cooldown(now).is_some()
            {
                // Coalesce rapid drag input inside the minimum VRR interval onto a lazy
                // one-shot timer (SyncInterval = 0) instead of falling onto frame_waitable
                // (SyncInterval = 1), which would interleave non-discardable presents and
                // build a multi-frame DWM queue backlog on FLIP_SEQUENTIAL swap chains.
                self.schedule_pending = true;
                self.deferred = true;
                return;
            }
            self.pacer.disarm_cooldown();
        }
        // During a paced drag or wheel burst on a shown window, `presents_now` always defers
        // to the swap chain's next frame signal: coalesce `shown_now()` diffing to once per
        // frame in `paint_now` instead of running on every 1-8 kHz mouse move. With the
        // signal in hand already, no other comes: this change paints now.
        if driven && self.show && self.last.is_some() && !in_hand {
            self.schedule_pending = true;
            self.deferred = true;
            return;
        }
        self.schedule_pending = false;
        self.collect_changes();
        if !self.whole && self.parts.is_empty() {
            return;
        }
        let target = &mut self.target;
        let mut took_signal = false;
        if in_hand
            || presents_now(self.show, driven, || {
                took_signal = target.as_mut().is_some_and(Target::frame_ready);
                took_signal
            })
        {
            if self.trace.is_some() {
                self.trace_trigger = EditorTrigger::Input;
                self.trace_woke_qpc = Some(vblank_guard::qpc_now());
            }
            self.paint_logged(took_signal);
        } else {
            self.deferred = true;
        }
    }

    pub(super) fn sample_for_stretch(
        &mut self,
    ) -> (
        Option<snip_render::SwapSample>,
        Option<compositor_stats::DetailedCounts>,
    ) {
        #[cfg(test)]
        if let Some(pair) = self.stretch_samples.pop_front() {
            return pair;
        }
        self.pacer.check_monitor_changed(self.hwnd);
        self.pacer.ensure_nominal(self.hwnd);
        (
            self.target.as_ref().and_then(Target::swap_sample),
            compositor_stats::detailed_counts_for_target(self.pacer.target_key()),
        )
    }

    fn sample_for_recheck(&mut self) -> Option<compositor_stats::DetailedCounts> {
        #[cfg(test)]
        if let Some(sample) = self.recheck_samples.pop_front() {
            return sample;
        }
        self.pacer.check_monitor_changed(self.hwnd);
        self.pacer.ensure_nominal(self.hwnd);
        compositor_stats::detailed_counts_for_target(self.pacer.target_key())
    }

    pub(super) fn note_burst_settled(&mut self) {
        if self.pacer.is_vrr_active() {
            self.pacer
                .note_burst_settled(compositor_stats::detailed_counts_for_target(
                    self.pacer.target_key(),
                ));
        }
    }

    fn sample_for_active_recheck(
        &mut self,
    ) -> (
        Option<snip_render::SwapSample>,
        Option<compositor_stats::DetailedCounts>,
    ) {
        let comp = self.sample_for_recheck();
        let swap = if comp.is_none() {
            self.target.as_ref().and_then(Target::swap_sample)
        } else {
            None
        };
        (swap, comp)
    }

    pub(super) fn note_trace_input(&mut self) {
        if self.trace.is_none() {
            return;
        }
        let q = vblank_guard::qpc_now();
        self.trace_input_count = self.trace_input_count.saturating_add(1);
        if self.trace_first_input_qpc.is_none() {
            self.trace_first_input_qpc = Some(q);
        }
        self.trace_last_input_qpc = Some(q);
    }

    fn trace_kind_at(&self, now: Instant) -> EditorTraceKind {
        if self.markup.drags() {
            EditorTraceKind::Markup
        } else if self.pan_drag.is_some() {
            EditorTraceKind::Pan
        } else if self.crop_drag.is_some() {
            EditorTraceKind::Crop
        } else if self.wheeled || self.wheeling {
            EditorTraceKind::Wheel
        } else if self.zoom_gliding(now)
            || self.flyout_reveal().is_some()
            || self.flyout_motion.running(now)
            || self.flyout_looks.running(now)
            || self.row_motion.running(now)
            || self.row_looks.running(now)
            || self.spot_running(now)
            || self.frame_running(now)
            || self.crop_motion.running(now)
            || self.tip_motion.running(now)
            || self.zoom_chip_motion.running(now)
            || self.picker.as_ref().is_some_and(|k| k.motion.running(now))
            || self.magnifier_fade.running(now)
            || self.picker_leaving.is_some()
            || self.words_motion.running(now)
            || self.chips_motion.running(now)
            || self.chip_copies.running(now)
            || self.toast.is_some()
            || self.scan_glow.is_some()
            || self.question_moving(now)
        {
            EditorTraceKind::Anim
        } else {
            EditorTraceKind::Other
        }
    }

    /// Computes what changed since [`State::last`] and appends the touched window rectangles
    /// to [`State::parts`], those where the canvas changed to [`State::under`] too.
    pub(super) fn collect_changes(&mut self) {
        if self.markup.place_caption_controls(self.view(), None) {
            self.hide_tooltip();
        }
        self.place_chips();
        self.sync_picker();
        self.mark_copied();
        let now = self.shown_now();
        let reach = self.px(SHADOW_REACH_DIP);
        // A flyout that appears (or replaces another kind) opens; one that goes fades out
        // over its acrylic, kept until it has. Its frames need their resources first, so
        // its opening starts after.
        let opened = match (&now.flyout, self.last.as_ref().map(|l| &l.flyout)) {
            (Some((_, kind)), Some(Some((_, before)))) => kind != before,
            (Some(_), _) => true,
            (None, _) => false,
        };
        if now.pinned_format.is_some() {
            if self.pinned_scene.is_none() && opened {
                self.pinned_scene = self.flyout_scene.take();
            }
        } else {
            self.pinned_scene = None;
        }
        if opened {
            // Any flyout or menu opening takes the toast's place (the Windows way).
            self.dismiss_toast();
            self.prepare_flyout();
        }
        let time = self.frame_now();
        self.flyout_motion
            .update_flyout(self.markup.flyout.as_ref(), time);
        // Only once it has begun to leave: one that had settled open was not moving before.
        if now.flyout.is_none() && !self.flyout_motion.running(time) {
            self.flyout_scene = None;
        }
        if let Some(last) = self.last.take() {
            fn changed(
                parts: &mut Vec<Rect>,
                current: Option<Print>,
                previous: Option<Print>,
                reach: i32,
            ) {
                if current != previous {
                    for p in [current, previous].into_iter().flatten() {
                        parts.push(p.rect.grow(reach));
                    }
                }
            }
            changed(&mut self.parts, now.bar, last.bar, 0);
            changed(
                &mut self.parts,
                now.pinned_format,
                last.pinned_format,
                reach,
            );
            if now.flyout != last.flyout {
                for (f, _) in [&now.flyout, &last.flyout].into_iter().flatten() {
                    self.parts.push(f.rect.grow(reach));
                }
            }
            changed(&mut self.parts, now.tooltip, last.tooltip, reach);
            changed(&mut self.parts, now.zoom_chip, last.zoom_chip, reach);
            changed(&mut self.parts, now.magnifier, last.magnifier, 0);
            changed(&mut self.parts, now.toast, last.toast, 0);
            if now.words != last.words {
                let changed = self.words_parts(last.words, now.words);
                self.under.extend(&changed);
                self.parts.extend(changed);
            }
            if now.chips != last.chips {
                for c in [&now.chips, &last.chips].into_iter().flatten() {
                    self.under.push(c.rect);
                    self.parts.push(c.rect);
                }
            }
            if now.picker != last.picker {
                for (k, _) in [&now.picker, &last.picker].into_iter().flatten() {
                    self.parts.push(k.rect);
                }
                // The picker's format menu opening takes the toast's place too.
                let menu = |s: &Option<(Print, bool)>| s.is_some_and(|(_, open)| open);
                if menu(&now.picker) && !menu(&last.picker) {
                    self.dismiss_toast();
                }
            }
            if now.crop != last.crop {
                let reach = selection_marks_reach(self.scale);
                match (now.crop, last.crop) {
                    // A crop moved: its marks and the dim between where it was and is.
                    (Some(a), Some(b)) => {
                        let bands = crop_bands(a, b, reach);
                        self.under.extend(bands);
                        self.parts.extend(bands);
                    }
                    // The crop tool on or off: the dim over the whole picture.
                    _ => {
                        let r = self.shown().whole_pixels().grow(reach);
                        self.under.push(r);
                        self.parts.push(r);
                    }
                }
            }
        } else {
            self.whole = true;
        }
        self.last = Some(now);
        #[cfg(test)]
        {
            self.scheduled = (!self.whole).then(|| self.parts.clone());
        }
        let (view, canvas) = (self.view(), self.canvas());
        for d in self.markup.take_dirty_parts() {
            let r = view.to_target(RectF::from(d));
            if let Some(r) = r.intersect(&canvas) {
                self.under.push(r);
                self.parts.push(r);
            }
        }
        // A flyout made ready above shows all of this already.
        if opened && let Some(scene) = &mut self.flyout_scene {
            scene.seen = self.under.len();
        }
    }

    /// Before a frame: each panel's picture of the canvas under it is made again when it is
    /// out of date, the panel then painted again. Once a frame, however many changes came
    /// since the last; a change clear of a panel leaves its picture and its blur as they are.
    fn refresh_glass(&mut self) {
        let mut under = std::mem::take(&mut self.under);
        let reach = self.px(SHADOW_REACH_DIP);
        if self.acrylic {
            if let Some(rect) = self.markup.pinned_format().map(|f| f.rect) {
                let area = self.sample_area(rect);
                if self.canvas_scene_stale(area, self.pinned_scene.as_ref(), &under) {
                    self.pinned_scene = area.and_then(|r| self.flyout_sample(r));
                    self.parts.push(rect.grow(reach));
                }
            }
            if let Some(rect) = self.markup.flyout.as_ref().map(|f| f.rect)
                && self.canvas_scene_stale(self.scene_area(), self.flyout_scene.as_ref(), &under)
            {
                self.make_flyout_scene();
                self.parts.push(rect.grow(reach));
            }
            if self.toast.is_some()
                && self.canvas_scene_stale(
                    self.toast_scene_area(),
                    self.toast_scene.as_ref(),
                    &under,
                )
            {
                self.make_toast_scene();
                if let Some(t) = self.toast_shown() {
                    self.parts.push(t.area());
                }
            }
            if self.canvas_scene_stale(self.picker_scene_area(), self.picker_scene.as_ref(), &under)
            {
                self.make_picker_scene();
                if let Some(r) = self.picker_area() {
                    self.parts.push(r);
                }
            }
        }
        under.clear();
        self.under = under;
        for scene in [
            &mut self.pinned_scene,
            &mut self.flyout_scene,
            &mut self.toast_scene,
            &mut self.picker_scene,
        ]
        .into_iter()
        .flatten()
        {
            scene.seen = 0;
        }
    }

    /// Whether the pointer or the wheel drives the picture: a markup drag (a stroke, a
    /// shape, the slider), the crop's or a pan's drag, a wheel message. Its frames then
    /// come on the swap chain's signal only ([`presents_now`]).
    pub(super) fn driven(&self) -> bool {
        self.markup.drags() || self.crop_drag.is_some() || self.pan_drag.is_some() || self.wheeled
    }

    /// Paints the frame; after a graphics reset (seen here or by another window sharing
    /// the renderer), recovers and tries once more. A device lost again then gives this
    /// frame up (the next one recovers again), so recovery never calls itself.
    pub(super) fn paint_logged(&mut self, took_signal: bool) {
        if let Err(e) = self.paint_now_with(took_signal) {
            warn!("editor: cannot paint: {e}");
            if self.needs_recovery()
                && self.recover()
                && let Err(e) = self.paint_now_with(false)
            {
                warn!("editor: cannot paint after the graphics reset; frame given up: {e}");
            }
        }
    }

    /// Whether the device is lost, or the swap chain and the picture are on one lost
    /// before (another window made the new device).
    pub(super) fn needs_recovery(&self) -> bool {
        self.built_on != self.renderer.generation() || self.renderer.device_lost()
    }

    /// Makes the swap chain and the picture again after a graphics reset, to paint
    /// everything with, and the shared renderer's device first unless another window made
    /// it already. False when they cannot be made.
    pub(super) fn recover(&mut self) -> bool {
        self.spot_cancel();
        // A failed attempt can itself make a new generation. Only a
        // new device already available at entry gets a fresh timer.
        let allow_timer = self
            .recover_after
            .is_none_or(|(_, failed)| failed != self.renderer.generation());
        if self.recover_after.is_some() && self.show {
            // SAFETY: our own window and timer, also when a new reset
            // or user activity got here before the timer message.
            let _ = unsafe { KillTimer(Some(self.hwnd), RECOVERY_TIMER) };
        }
        crate::app::rebuilding_device();
        self.target = None;
        self.image = None;
        self.picture_layer.get_mut().take();
        self.reset_samples();
        self.painted = None;
        self.shared_output = SharedOutput::default();
        // An automatic copy on the lost device never comes: the next step copies again.
        if self.drop_copy_back() {
            self.auto.not_copied();
        }
        let r = &self.renderer;
        let made = r.recover_if_lost().and_then(|_| {
            let t = r.for_paced_window(self.hwnd.0 as isize, true)?;
            let i = r.image_of(&self.picture)?;
            Ok((t, i))
        });
        match made {
            Ok((t, i)) => {
                self.recover_after = None;
                self.built_on = self.renderer.generation();
                self.pacer.reset_session();
                self.waitable_stale = false;
                self.frame_in_hand = false;
                self.target = Some(t);
                self.image = Some(i);
                self.whole = true;
                self.backdrop = snip_render::Backdrop::new(0.0);
                self.pinned_backdrop = snip_render::Backdrop::new(0.0);
                self.toast_backdrop = snip_render::Backdrop::new(0.0);
                self.picker_backdrop = snip_render::Backdrop::new(0.0);
                self.picker_ready = None;
                self.picker_scene = None;
                self.pinned_scene = None;
                self.make_flyout_scene();
                self.make_toast_scene();
                self.make_picker_scene();
                true
            }
            Err(e) => {
                warn!("editor: cannot recover from the graphics reset: {e}");
                self.recovery_failed(allow_timer);
                false
            }
        }
    }

    pub(super) fn recovery_failed(&mut self, allow_timer: bool) {
        self.deferred = false;
        self.anim_boost = None;
        self.pacer.disarm_cooldown();
        // One automatic retry. On persistent failure let later activity
        // retry at most twice a second. Never loop while idle.
        let generation = self.renderer.generation();
        let delay = Duration::from_millis(u64::from(RECOVERY_DELAY_MS));
        self.recover_after = Some((self.frame_now() + delay, generation));
        if allow_timer && self.show && !self.closing && !self.closed {
            // SAFETY: this window is ours. Its destruction ends the timer.
            unsafe { SetTimer(Some(self.hwnd), RECOVERY_TIMER, RECOVERY_DELAY_MS, None) };
        }
    }

    /// Paints what waits ([`State::parts`], or everything) and presents it.
    pub(super) fn paint_now(&mut self) -> Result<(), WinError> {
        self.paint_now_with(false)
    }

    /// Like [`State::paint_now`], recording whether this turn actually consumed a swap-chain
    /// waitable signal so unchanged ticks never bank a fictitious [`State::frame_in_hand`] credit.
    fn paint_now_with(&mut self, took_signal: bool) -> Result<(), WinError> {
        let immediate = std::mem::take(&mut self.present_immediate_next);
        let had_signal = signal_for_paint(took_signal, &mut self.frame_in_hand, || {
            self.target.as_mut().is_some_and(Target::frame_ready)
        });
        self.deferred = false;
        if std::mem::take(&mut self.schedule_pending) {
            self.collect_changes();
            if !self.whole && self.parts.is_empty() {
                // Keep the display's signal only if one was actually taken for this turn.
                self.frame_in_hand = had_signal;
                self.anim_boost = None;
                return Ok(());
            }
        }
        #[cfg(test)]
        {
            let (lose, tried) = &mut self.lose_paints;
            *tried += 1;
            if *lose > 0 {
                *lose -= 1;
                self.renderer.simulate_device_lost();
            }
        }
        if self.target.is_none() {
            return Ok(());
        }
        self.check_preview();
        let caption_tick = self.markup.step_caption(self.frame_now(), self.animations);
        if let Some((area, _)) = caption_tick {
            let r = self.view().to_target(RectF::from(area));
            self.under.push(r);
            self.parts.push(r);
        }
        self.refresh_glass();
        // Taken out while the frame paints (`self` is borrowed mutably meanwhile), put back
        // after.
        let Some(mut target) = self.target.take() else {
            return Ok(());
        };
        let mut merged = std::mem::take(&mut self.merged);
        let by_parts = !self.whole && target.can_present_parts();
        if by_parts {
            merge_into(&self.parts, &mut merged);
        }
        let parts = by_parts.then_some(merged.as_slice());
        // Parts all off the window present nothing (a last frame asked for with none): keep any
        // real signal that was taken for this turn.
        let size = target.size();
        let bounds = Rect {
            left: 0,
            top: 0,
            right: size.w as i32,
            bottom: size.h as i32,
        };
        let skipped_present = parts
            .as_ref()
            .is_some_and(|p| p.iter().all(|r| r.intersect(&bounds).is_none()));
        self.frame_in_hand = skipped_present && had_signal;
        let now = self.frame_now();
        self.frame_time = Some(now);
        let tracing = self.trace.is_some();
        let paint_start_qpc = tracing.then(vblank_guard::qpc_now);
        let trace_kind = tracing.then(|| self.trace_kind_at(now));
        let trace_trigger = std::mem::replace(&mut self.trace_trigger, EditorTrigger::Direct);
        let trace_woke_qpc = self.trace_woke_qpc.take();
        let trace_input_count = std::mem::take(&mut self.trace_input_count);
        let trace_first_input_qpc = self.trace_first_input_qpc.take();
        let trace_last_input_qpc = self.trace_last_input_qpc.take();
        if let Some(k) = &mut self.picker {
            k.motion.update(&k.bar, None, now);
        }
        self.tip_motion.update(self.tooltip.as_ref(), now);
        self.zoom_chip_motion.update(self.zoom_chip.as_ref(), now);
        self.update_question(now);
        if let Some(row) = self.markup.shown_toolbar() {
            if self.row_motion.showing() {
                self.row_motion.update(Some(row), now);
            } else {
                self.row_motion.show_at_once(row);
            }
            self.row_looks.update(row, now);
        }
        self.flyout_looks.update(self.markup.flyout.as_ref(), now);
        let chips = if self.chips_shown() {
            self.scan.chips.as_slice()
        } else {
            &[]
        };
        self.chip_copies.update(chips.iter().map(|c| &c.copy), now);
        self.chips_motion.update(chips, now);
        let highlights = self.shown_highlights();
        self.words_motion.update(highlights.as_ref(), now);
        let painting = Instant::now();
        // A zoom gliding: this frame paints where it has got to; everything else keeps
        // where it lands.
        let gliding = self.zoom_gliding(now);
        let landed = (self.zoom, self.pan);
        if gliding {
            (self.zoom, self.pan) = self.shown_view_at(now);
        } else {
            self.zoom_glide = None;
        }
        // A zoom past a power of two needs every stroke shown made again: a few a frame once
        // it has settled.
        // (Never on a window that does not show: no frame follows there.)
        let factor = std::mem::replace(&mut self.painted_zoom, self.zoom.factor);
        let zooming = self.show && (self.wheeling || gliding || factor != self.zoom.factor);
        target.limit_ink(if zooming {
            Some(0)
        } else {
            self.ink_stands_in.then_some(INK_ONCE_SETTLED)
        });
        #[cfg(test)]
        let paint_t = Instant::now();
        self.sample_frame(now);
        let painted = self.paint_into(&mut target, parts);
        #[cfg(test)]
        let painted = if std::mem::take(&mut self.fail_paint) {
            Err(WinError::new("test: paint", -1))
        } else {
            painted
        };
        if painted.is_err() {
            // Spotlight's kept tiles may lack what this frame did not draw.
            self.picture_layer.get_mut().take();
        }
        self.finish_frame_paint();
        #[cfg(test)]
        let paint_ms = paint_t.elapsed().as_secs_f64() * 1000.0;
        (self.zoom, self.pan) = landed;
        #[cfg(test)]
        {
            self.presented = parts.map(<[Rect]>::to_vec);
        }
        let paint_done_qpc = tracing.then(vblank_guard::qpc_now);
        let sync_interval = u32::from(!immediate);
        let presented = painted.and_then(|()| match (parts, immediate) {
            (Some(p), true) => target.present_parts_immediate(p),
            (Some(p), false) => target.present_parts(p),
            (None, true) => target.present_immediate(),
            (None, false) => target.present(),
        });
        #[cfg(test)]
        self.frame_ms.push((
            paint_ms,
            paint_t.elapsed().as_secs_f64() * 1000.0 - paint_ms,
        ));
        let present_ts = if immediate || self.pacer.is_vrr_active() {
            self.pacer_now()
        } else {
            now
        };
        #[cfg(test)]
        let present_ts = self.pacer_clock.unwrap_or(present_ts);
        if presented.is_ok() && !skipped_present {
            if immediate {
                self.waitable_stale = true;
            }
            self.pacer.note_present(present_ts);
        }
        if let (Some(trace), Some(start_qpc), Ok(())) =
            (&mut self.trace, paint_start_qpc, &presented)
            && !skipped_present
        {
            let present_done_qpc = vblank_guard::qpc_now();
            let dirty_px = match parts {
                Some(p) => p
                    .iter()
                    .filter_map(|r| r.intersect(&bounds))
                    .map(|r| u64::from(r.width()) * u64::from(r.height()))
                    .sum(),
                None => u64::from(size.w) * u64::from(size.h),
            };
            let freq = vblank_guard::qpc_freq();
            trace.push(EditorTraceRow {
                window: 0,
                frame: 0,
                kind: trace_kind.unwrap_or(EditorTraceKind::Other),
                trigger: trace_trigger,
                input_count: trace_input_count,
                first_input_qpc: trace_first_input_qpc,
                last_input_qpc: trace_last_input_qpc,
                woke_qpc: trace_woke_qpc,
                paint_start_qpc: start_qpc,
                paint_done_qpc,
                present_done_qpc: Some(present_done_qpc),
                sync_interval: Some(sync_interval),
                present_id: target.last_present_count(),
                sample: target.swap_sample(),
                present_mode: target.presentation_mode(),
                dirty_px,
                comp_next_frame_qpc: target.compositor_next_frame_qpc(freq),
                comp: match self.pacer.target_key() {
                    Some(key) => compositor_stats::detailed_counts_for_target(Some(key)),
                    None => compositor_stats::detailed_counts_for_window(self.hwnd),
                },
            });
        }
        if self.picker.is_some()
            && let Some((opened, ready)) = self.picker_opened.take()
        {
            let frame = painting.elapsed();
            #[cfg(test)]
            {
                self.picker_first_frame = Some(ready);
            }
            // Provisional: a debug build's or a loaded machine's numbers only hint.
            debug!(
                frame_us = frame.as_micros() as u64,
                since_click_us = opened.elapsed().as_micros() as u64,
                made_ahead = ready,
                "editor: colour picker's first frame"
            );
        }
        let canvas = self.canvas();
        let all_ink = parts.is_none_or(|p| p.iter().any(|r| r.intersect(&canvas) == Some(canvas)));
        if target.ink_stood_in() {
            self.ink_stands_in = true;
        } else if all_ink {
            self.ink_stands_in = false;
        }
        self.target = Some(target);
        self.merged = merged;
        self.parts.clear();
        self.whole = false;
        // The ink a zoom left as it was: more of it at the display's next frame. The wheel's
        // timer and a glide bring their own.
        if self.ink_stands_in && !self.wheeling && !gliding {
            self.parts.push(canvas);
            self.deferred = true;
        }
        if let Some((area, true)) = caption_tick {
            self.parts.push(self.view().to_target(RectF::from(area)));
            self.deferred = true;
        }
        // A flyout still opening: its area again at the display's next frame.
        if let (Some(f), Some(_)) = (&self.markup.flyout, self.flyout_reveal()) {
            let r = f.rect.grow(self.px(SHADOW_REACH_DIP));
            self.parts.push(r);
            self.deferred = true;
        }
        // The same for one that closed while it fades out; its acrylic goes after it.
        match self.flyout_motion.ghost(now) {
            Some((g, _)) => {
                self.parts.push(g.rect.grow(self.px(SHADOW_REACH_DIP)));
                self.deferred = true;
            }
            None if self.markup.flyout.is_none() => self.flyout_scene = None,
            None => {}
        }
        // The same for the picker's bar while it enters, a button blends or its menu opens
        // or closes.
        if let Some(area) = self.picker_area()
            && self.picker.as_ref().is_some_and(|k| k.motion.running(now))
        {
            self.parts.push(area);
            self.deferred = true;
        }
        // Include one last paint to remove the fading cells or land at full opacity.
        if self.magnifier_fade.running(now)
            && let Some(view) = self.magnifier_fade.view(self.magnifier.as_ref(), now)
        {
            self.parts.push(view.magnifier.area());
            self.deferred = true;
        }
        for (motion, live) in [
            (&self.tip_motion, &self.tooltip),
            (&self.zoom_chip_motion, &self.zoom_chip),
        ] {
            if motion.running(now) {
                let reach = self.px(SHADOW_REACH_DIP);
                let ghost = motion.ghost(now).map(|(t, _)| t.rect);
                for r in live.as_ref().map(|t| t.rect).into_iter().chain(ghost) {
                    self.parts.push(r.grow(reach));
                }
                self.deferred = true;
            }
        }
        // The command row while it turns into the crop bar or back, or a button blends.
        if (self.row_motion.running(now) || self.row_looks.running(now))
            && let Some(row) = self.markup.shown_toolbar()
        {
            self.parts.push(row.rect);
            self.deferred = true;
        }
        // The open flyout while a row, a swatch or a knob blends.
        if self.flyout_looks.running(now)
            && let Some(f) = &self.markup.flyout
        {
            let bounds = self.flyout_looks.paint_bounds(f);
            self.parts.push(bounds.grow(self.px(SHADOW_REACH_DIP)));
            self.deferred = true;
        }
        if self.spot_running(now) {
            self.spot_dirty();
            self.deferred = true;
        }
        // Repaint the canvas as zoom, frame or crop changes and once more at rest.
        // A still view cropped to the whole picture needs only the marks, with no dim.
        if gliding || self.frame_running(now) || self.crop_motion.running(now) {
            match self.crop_painted(Some(now)) {
                Some((c, _))
                    if !gliding
                        && self.crop.or(self.crop_gone) == Some(self.full())
                        && self.markup.doc.crop().is_none() =>
                {
                    self.parts
                        .extend(crop_bands(c, c, selection_marks_reach(self.scale)));
                }
                _ => self.parts.push(self.canvas()),
            }
            self.deferred = true;
        }
        // And for the bar that went, while it fades out and slides up.
        if let Some(leaving) = self.picker_leaving.take() {
            match self.picker_ghost_area(&leaving, now) {
                Some(area) => {
                    self.parts.push(area);
                    self.deferred = true;
                    self.picker_leaving = Some(leaving);
                }
                None if self.picker.is_none() => self.picker_scene = None,
                None => {}
            }
        }
        // Scan text's highlights and chips while they fade in or out: round them only.
        if self.words_motion.running(now) {
            let ghost = self.words_motion.ghost(now).map(|(h, _)| h);
            let live = highlights.filter(|_| self.words_motion.live(now).is_some());
            for h in ghost.as_deref().into_iter().chain(live.as_ref()) {
                if let Some(r) = self.highlights_area(h) {
                    self.parts.push(r);
                }
            }
            self.deferred = true;
        }
        if self.chips_motion.running(now) {
            let reach = self.px(SHADOW_REACH_DIP);
            for (c, _) in self.chips_motion.ghosts(now) {
                self.parts.push(c.rect.grow(reach));
            }
            for c in &self.scan.chips {
                if self.chips_motion.live(c, now).is_some() {
                    self.parts.push(c.rect.grow(reach));
                }
            }
            self.deferred = true;
        }
        // The same for the chips while a copy button's glyph cross-fades.
        if self.chip_copies.running(now)
            && let Some(chips) = self.chips_print()
        {
            self.parts.push(chips.rect);
            self.deferred = true;
        }
        // The same for a toast that comes in or fades out.
        self.toast_frame();
        // Scan text's glow while it turns or fades out.
        self.scan_glow_frame(now);
        // The unsaved-changes question while it opens, fades out or a button blends: its
        // smoke darkens the whole window.
        if self.question_moving(now) {
            self.whole = true;
            self.deferred = true;
        }
        if self.deferred && self.show {
            if self.pacer.is_vrr_active() {
                if self.driven() {
                    // While a drag is still active under confirmed VRR, keep co-running
                    // button/hover fades on the drag cooldown timer rather than falling onto
                    // frame_waitable (which would interleave sync_interval = 1 mid-drag).
                    self.pacer.arm_drag_cooldown(present_ts);
                } else {
                    self.pacer.disarm_cooldown();
                    if self.press_boost.is_none() && self.anim_boost.is_none() {
                        self.anim_boost = snip_render::ClockBoost::start();
                    }
                }
            } else {
                self.pacer.disarm_cooldown();
                self.anim_boost = None;
            }
        } else {
            self.pacer.disarm_cooldown();
            self.anim_boost = None;
            if self.was_animating {
                self.note_burst_settled();
            }
        }
        self.was_animating = self.deferred;
        self.frame_time = None;
        presented
    }
}

/// Whether `p` is on `bar` or its open menu.
pub(super) fn over_bar(bar: &Bar, p: Point) -> bool {
    bar.rect.contains(p) || (bar.menu_open() && bar.menu.rect.contains(p))
}

/// Whether a frame changed by input presents now: always on a window never shown (tests);
/// while the pointer or the wheel drives the picture (`driven`), never, so the frame signal
/// is left for the loop's wait and the frame comes there, once per refresh with all the
/// input handled before it. Taking the signal on a move while the display is busy
/// would cost a frame. Otherwise, present
/// when the display can take one (`ready`, which takes the signal).
fn presents_now(show: bool, driven: bool, ready: impl FnOnce() -> bool) -> bool {
    !show || (!driven && ready())
}

/// Every paint that bypassed the wait takes any available signal, even the first paint
/// before showing the window. Leaving that one for the next input can put a whole stroke
/// one refresh behind. A signal kept from a skipped paint still counts if none is ready.
fn signal_for_paint(took_signal: bool, in_hand: &mut bool, ready: impl FnOnce() -> bool) -> bool {
    let kept = std::mem::take(in_hand);
    took_signal || ready() || kept
}

/// What to repaint round a crop rectangle that moves from `a` to `b` (window pixels), its
/// marks reaching `reach` either way: four bands along its edges, from where each edge was
/// to where it is, that hold both rectangles' marks and the dim that changes between them.
/// They only touch, so [`merge_into`] keeps them apart (one that shrank to nothing is dropped).
fn crop_bands(a: Rect, b: Rect, reach: i32) -> [Rect; 4] {
    let span = |p: i32, q: i32| (p.min(q) - reach, p.max(q) + reach);
    let (left, right) = (span(a.left, b.left), span(a.right, b.right));
    let (top, bottom) = (span(a.top, b.top), span(a.bottom, b.bottom));
    let across = |(t, b): (i32, i32)| Rect {
        left: left.0,
        top: t,
        right: right.1,
        bottom: b,
    };
    let down = |(l, r): (i32, i32)| Rect {
        left: l,
        top: top.1,
        right: r,
        bottom: bottom.0,
    };
    [across(top), across(bottom), down(left), down(right)]
}

/// `parts` with overlapping ones joined, at most eight (more are one bounding box), into
/// `out` (cleared first, its room kept).
fn merge_into(parts: &[Rect], out: &mut Vec<Rect>) {
    out.clear();
    for r in parts.iter().filter(|r| !r.is_empty()) {
        let mut r = *r;
        while let Some(i) = out.iter().position(|o| o.intersect(&r).is_some()) {
            r = r.union(&out.swap_remove(i));
        }
        out.push(r);
    }
    if out.len() > 8 {
        let all = out.iter().skip(1).fold(out[0], |a, b| a.union(b));
        out.clear();
        out.push(all);
    }
}
