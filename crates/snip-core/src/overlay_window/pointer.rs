//! The pointer: moving, pressing, releasing, wheel, right and middle click, and presses
//! taken from a notification banner.

use super::*;

/// The game can release the pointer before the worker publishes its observations.
/// Hold one drag until it is safe to replay. Capture loss or expiry ends it.
pub(super) struct PendingGamePointer {
    pub(super) session_id: u64,
    pub(super) since: Instant,
    pub(super) down: Point,
    pub(super) shift: bool,
    pub(super) moves: Vec<Point>,
    pub(super) up: Option<Point>,
}

/// Where the main button went down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Press {
    /// On the capture bar or its menu. Only the pressed control can act on release.
    Controls(Option<ControlId>),
    /// Quick markup's: the drawing tool, the toolbar or a flyout ([`Markup::route_pointer`]
    /// routes the rest of the drag).
    Markup,
    /// On the screen: the selection gets the drag.
    Selection,
    /// A press that only closed the menu.
    Swallowed,
    /// On a QR chip's button: it acts on release over the same button.
    Chip(ControlId),
}

impl State {
    /// A press taken from the notification banner is under way and still the overlay's.
    pub(super) fn fed_pressing(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.fed_press && s.press.is_some())
    }

    /// A main-button press at `p` landed on another program's notification banner, which
    /// never got it ([`WM_OVERLAY_FED_DOWN`]): the overlay takes it as its own
    /// `WM_LBUTTONDOWN`.
    pub(super) fn on_fed_down(&mut self, hwnd: HWND, p: Point) {
        let Some(s) = &mut self.session else { return };
        if s.press.is_some() {
            return;
        }
        s.fed_press = true;
        s.handover = None;
        info!("overlay: a press on a notification banner came to the overlay");
        self.mouse_shift = key_down(VK_SHIFT.0);
        // SAFETY: our own window, on its thread.
        unsafe { SetCapture(hwnd) };
        self.on_down(p);
    }

    /// The pointer moved over the banner during a press taken from it
    /// ([`WM_OVERLAY_FED_MOVE`]): its latest point, as a move with the button held.
    pub(super) fn on_fed_move(&mut self) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.banner_click.is_none())
        {
            self.take_banner();
        }
        let Some(p) = self
            .session
            .as_ref()
            .and_then(|s| s.banner_click.as_ref())
            .and_then(snip_win::BannerClick::take_move)
        else {
            return;
        };
        if !self.fed_pressing() {
            return;
        }
        self.mouse_shift = key_down(VK_SHIFT.0);
        self.on_move_with_ctrl(p, true, None);
    }

    /// The release of a press taken from the banner, at `p` ([`WM_OVERLAY_FED_UP`]): as the
    /// overlay's own `WM_LBUTTONUP`.
    pub(super) fn on_fed_up(&mut self, p: Point) {
        let Some(s) = &mut self.session else { return };
        if !std::mem::take(&mut s.fed_press) {
            return;
        }
        self.mouse_shift = key_down(VK_SHIFT.0);
        self.on_up(p);
        // SAFETY: plain call; releasing a capture we do not hold does nothing.
        unsafe {
            let _ = ReleaseCapture();
        }
    }

    /// A turn of the wheel, `delta` in Windows' wheel units: with Ctrl the lens's zoom,
    /// otherwise the zones' level ([`State::zone_wheel`]). True when taken.
    pub(super) fn on_wheel(&mut self, delta: i32, ctrl: bool) -> bool {
        if !self.allow_pointer_input() {
            return false;
        }
        if self
            .session
            .as_mut()
            .is_some_and(|s| s.markup.format_wheel(delta))
        {
            self.hide_tip();
            self.redraw();
            return true;
        }
        if ctrl {
            let cleared = self.clear_zone_for_pointer(Some(true));
            let zoom = self.lens_zoom;
            let used = self.lens_wheel(delta);
            // A zoom change already painted the departing line.
            if cleared && self.lens_zoom == zoom {
                self.redraw();
            }
            used
        } else {
            self.cancel_zone_shortcut();
            self.zone_wheel(delta)
        }
    }

    #[cfg(test)]
    pub(super) fn on_move(&mut self, p: Point, button_down: bool) {
        self.on_move_with_ctrl(p, button_down, None);
    }

    pub(super) fn on_move_with_ctrl(
        &mut self,
        p: Point,
        button_down: bool,
        msg_ctrl: Option<bool>,
    ) {
        self.on_move_handled(p, button_down, msg_ctrl, Instant::now());
    }

    /// The pointer moved to `p`; `button_down` is whether the main button is held (MK_LBUTTON).
    /// When its handling began is kept meanwhile ([`State::move_at`]), for the log of the
    /// frames it presents.
    ///
    /// In Window mode with no button held, the move is taken where the pointer is now (the
    /// message's position may be older than what the compositor's clock last read, and
    /// would bring back the highlight before it), and the pointer is watched on the
    /// compositor's clock from here while it keeps moving ([`State::watch_pointer`]).
    pub(super) fn on_move_handled(
        &mut self,
        p: Point,
        button_down: bool,
        msg_ctrl: Option<bool>,
        now: Instant,
    ) {
        if self.pending_game_pointer.is_some() && self.buffer_drag(DragEvent::Move(p, button_down))
        {
            return;
        }
        // An unfocused lens polls Ctrl directly. With the lens off or focus ours,
        // MK_CONTROL supplies Ctrl without a keyboard query on each move.
        let unfocused = self
            .session
            .as_ref()
            .is_some_and(|s| s.activation == Activation::Unfocused);
        if unfocused && self.selection_magnifier != MagnifierMode::Off {
            self.sync_ctrl();
        } else if let Some(ctrl) = msg_ctrl {
            self.mouse_ctrl = ctrl;
            if self.session.as_ref().is_some_and(|s| s.ctrl.held() != ctrl) {
                self.set_ctrl(ctrl, now);
            }
        } else {
            self.sync_ctrl();
        }
        // A game pinning the pointer snaps it back each frame: those moves are no pace's.
        let (warped, broke) = self
            .session
            .as_mut()
            .filter(|s| s.activation == Activation::Unfocused)
            .and_then(|s| s.cursor_trap.as_mut())
            .map_or((false, false), |trap| {
                let broke = trap.on_move(p, now);
                (trap.snapped_back(), broke)
            });
        if broke {
            self.trap_broken();
            if self.session.is_none() {
                return;
            }
        }
        self.move_at = Some(now);
        self.move_warped = warped;
        let before = self.session.as_ref().and_then(|s| s.last_pointer);
        let read = (!button_down && self.hovering())
            .then(|| (self.pointer_now)())
            .flatten();
        let p = read.unwrap_or(p);
        if !warped
            && before != Some(p)
            && let Some(s) = &mut self.session
        {
            s.zone_log.moved.get_or_insert(now);
        }
        self.handle_move(p, button_down);
        self.move_at = None;
        self.move_warped = false;
        let watch = read.is_some() && self.hovering();
        match (&mut self.hover_watch, watch) {
            (_, false) => self.hover_watch = None,
            (Some(watch), true) => watch.message(p, now),
            (None, true) => self.hover_watch = Some(PointerWatch::after(before, p, now)),
        }
    }

    /// Window mode, or the colour picker, with no button held: the highlight (or the
    /// picker's magnifier) follows the pointer. (The lens while selecting follows it by
    /// itself, [`State::lens_at`].)
    pub(super) fn hovering(&self) -> bool {
        self.session.as_ref().is_some_and(|s| {
            s.press.is_none()
                && (s.selection.mode() == Mode::Window || s.is_picker() || self.zones_on(s))
        })
    }

    pub(super) fn handle_move(&mut self, p: Point, button_down: bool) {
        let mods = snip_draw::Mods {
            shift: self.mouse_shift,
        };
        let lens_before = self.lens_at();
        let Some(s) = &mut self.session else { return };
        s.last_pointer = Some(p);
        if s.press.is_some() && !button_down {
            // The release went elsewhere (the capture was lost, or the button came up over
            // another window): without this, the drag would follow the pointer with no button
            // held until the next click.
            self.on_lost_release(p);
            return;
        }
        if s.is_picker() {
            self.picker_move(p);
            return;
        }
        if s.press == Some(Press::Markup) {
            s.markup_at = Some(p);
            if s.markup.inking() && s.ink.is_some() {
                let time = (self.message_time)();
                self.add_ink(MovePoint { at: p, time }, false);
                return;
            }
            // A stroke, the slider or a press on a button: no hover meanwhile.
            match s
                .markup
                .route_pointer(&s.selection, p, PointerKind::Move, mods)
            {
                Route::ToTool(effect) => self.drawn(effect, false),
                Route::ToFlyout(ControlId::Thickness | ControlId::BlurStrength) => {
                    // The intensity restyles a selected blur: its pixels repaint.
                    let effect = s.markup.slide(p.x, &self.layout);
                    self.drawn(effect, true);
                }
                Route::ToText => self.select_words(p, false),
                _ => {}
            }
            return;
        }
        // A bar that is away takes no hover.
        let away = bar_away(s);
        let mut hover_changed = s.bar.hover((!away).then_some(p));
        hover_changed |= s.markup.hover(Some(p));
        // A QR chip's button looks hovered, unless a bar or the flyout lies over it.
        let chip_hover =
            (s.press.is_none() && !over_capture_bar(s, p) && !s.markup.over_controls(p))
                .then(|| chip_at(s, p).and_then(|(_, b)| b))
                .flatten();
        if chip_hover != s.scan.shared.chip_hover {
            s.scan.shared.chip_hover = chip_hover;
            hover_changed = true;
        }
        // The chip under the pointer outlines its code.
        let chip_over =
            (s.press.is_none() && !over_capture_bar(s, p) && !s.markup.over_controls(p))
                .then(|| shown_chips(s).iter().rposition(|c| c.rect.contains(p)))
                .flatten();
        if chip_over != s.scan.chip_over {
            s.scan.chip_over = chip_over;
            hover_changed = true;
        }
        let word_at = if s.press.is_none() {
            Self::word_point(s, p, || chip_over.is_some())
        } else {
            None
        };
        hover_changed |= s.scan.shared.hover(&self.text, word_at);
        let to_selection = match s.press {
            Some(Press::Selection) => true,
            Some(Press::Controls(_) | Press::Swallowed | Press::Markup | Press::Chip(_)) => false,
            None => !over_controls(s, p),
        };
        // Rectangle mode's zone under the pointer, before the selection takes the move: a
        // press that holds one lets it go once it is a drag.
        hover_changed |= self.hover_zone(p);
        self.zones_to_snap();
        let Some(s) = &mut self.session else { return };
        let (effective, guides_changed) =
            if to_selection && s.press == Some(Press::Selection) && s.selection.zone().is_none() {
                self.magnetic_snap_point(p, SnapTrigger::Move)
            } else if s.press.is_none() {
                let allow = to_selection
                    && !holds_back(s, p)
                    && s.selection.mode() == Mode::Rectangle
                    && s.selection.zone().is_none()
                    && (s.selection.region().is_none() || s.selection.press_restarts(p));
                (p, self.magnetic_snap_hover(p, allow))
            } else {
                (p, false)
            };
        hover_changed |= guides_changed;
        let Some(s) = &mut self.session else { return };
        let outcome = if to_selection {
            let outcome = s.selection.on_pointer(Pointer::Move(effective));
            s.note_window_hover();
            outcome
        } else {
            Outcome::None
        };
        let pressed = s.press.is_some();
        if !pressed {
            hover_changed |= self.track_tip(Some(p));
        }
        // The lens while selecting follows the pointer, the drag at its pace: where it is,
        // where it was.
        self.pace_loupe(p);
        hover_changed |= self.lens_at() != lens_before;
        match outcome {
            Outcome::None if hover_changed => self.redraw(),
            other => self.apply(other),
        }
    }

    /// Adds to the stroke the pointer's positions up to `m` ([`InkTrail::take`]) and marks
    /// what they changed for the next frame.
    pub(super) fn add_ink(&mut self, m: MovePoint, ahead: bool) {
        let mods = snip_draw::Mods {
            shift: self.mouse_shift,
        };
        let history = self.move_history;
        let Some(s) = &mut self.session else { return };
        let Some(ink) = &mut s.ink else { return };
        let mut effect = Effect::None;
        for &q in ink.take(m, ahead, history) {
            if let Route::ToTool(e) =
                s.markup
                    .route_pointer(&s.selection, q, PointerKind::Move, mods)
                && e != Effect::None
            {
                effect = e;
            }
        }
        self.drawn(effect, false);
    }

    pub(super) fn on_down(&mut self, p: Point) {
        if !self.allow_press(p) {
            return;
        }
        self.pending_game_pointer = None;
        self.clear_zone_for_pointer(None);
        self.hide_tip();
        self.hide_hint();
        self.hide_key_tips();
        self.drop_toolbar_focus();
        let mods = snip_draw::Mods {
            shift: self.mouse_shift,
        };
        let Some(s) = &mut self.session else { return };
        s.last_pointer = Some(p);
        if s.markup.editing_label()
            && !s.markup.keeps_label(
                p,
                PointF {
                    x: p.x as f32 + 0.5,
                    y: p.y as f32 + 0.5,
                },
            )
        {
            let effect = s.markup.finish_label(true);
            self.drawn(effect, false);
        }
        let Some(s) = &mut self.session else { return };
        // Anything done after a start-over keeps it: Ctrl+Z no longer brings it back.
        s.start_over = None;
        if s.bar.menu_open() && !over_capture_bar(s, p) {
            s.bar.click(p);
            s.press = Some(Press::Swallowed);
            self.redraw();
            return;
        }
        // The text menu owns this press even over the capture bar or a
        // protected selection. Markup consumes outside presses to dismiss it.
        let caption_menu = s.markup.caption_menu_open();
        if !caption_menu && over_capture_bar(s, p) {
            let hit = s.bar.hit(p);
            s.press = Some(Press::Controls(hit));
            if let Some(id) = hit {
                press_look(&mut s.bar, id);
            }
            self.redraw();
            return;
        }
        // The colour picker: a click on the screen fixes the colour under it.
        if s.is_picker() {
            s.press = Some(Press::Swallowed);
            self.pick_at(p, self.mouse_shift);
            return;
        }
        // A QR chip, under the toolbar and its flyout: its buttons act on release.
        if !caption_menu
            && !s.markup.over_controls(p)
            && let Some((_, button)) = chip_at(s, p)
        {
            s.markup.close_flyout();
            s.press = Some(match button {
                Some(id) => {
                    chip_look(s, id, ControlState::Pressed);
                    Press::Chip(id)
                }
                None => Press::Swallowed,
            });
            self.redraw();
            return;
        }
        // With something drawn, a press that would start a new selection or move this one is
        // held back, and shows it.
        if !caption_menu && (holds_back(s, p) || locks_move(s, p)) {
            let what = if holds_back(s, p) {
                "outside"
            } else {
                "inside"
            };
            s.press = Some(Press::Swallowed);
            s.markup.close_flyout();
            self.held_back(p, what);
            return;
        }
        if !mods.shift && s.selection.region().is_some_and(|r| r.bounds().contains(p)) {
            s.markup
                .check_text_click(p, crate::markup::centre(p), &self.layout);
        }
        // Quick markup first: its toolbar and flyout, then a drawing tool inside the
        // selection; a handle, the outside and, without a tool, the inside go on to the
        // selection.
        let route = s
            .markup
            .route_pointer(&s.selection, p, PointerKind::Down, mods);
        if route != Route::ToSelection {
            s.press = Some(Press::Markup);
            s.markup_at = Some(p);
            s.ink = s.markup.inking().then(|| {
                InkTrail::new(MovePoint {
                    at: p,
                    time: (self.message_time)(),
                })
            });
            match route {
                Route::ToTool(effect) => self.drawn(effect, false),
                Route::ToToolbar(id) => {
                    if let Some(bar) = s.markup.shown_toolbar_mut() {
                        press_look(bar, id);
                    }
                    self.redraw();
                }
                Route::ToFlyout(id) => {
                    let mut effect = Effect::None;
                    if matches!(id, ControlId::Thickness | ControlId::BlurStrength) {
                        effect = s.markup.slide(p.x, &self.layout);
                    }
                    self.drawn(effect, true);
                }
                Route::ToText => self.select_words(p, true),
                Route::Swallowed | Route::ToSelection => self.redraw(),
            }
            return;
        }
        let Some(s) = &mut self.session else { return };
        // A press on a lit zone is a click until it moves: its start snaps only once it is a
        // drag ([`State::let_go_zone`]).
        let fresh_drag = s.selection.mode() == Mode::Rectangle
            && s.selection.zone().is_none()
            && (s.selection.region().is_none() || s.selection.press_restarts(p));
        if s.is_extractor() && self.text.enabled() {
            snip_ocr::prepare();
        }
        s.press = Some(Press::Selection);
        s.drag = Some(DragFrames::starting());
        let start_pt = if self.magnetic_edges && s.selection.mode() == Mode::Rectangle {
            if fresh_drag {
                self.magnetic_snap_start(p)
            } else {
                s.magnetic.gate.begin_drag(p, Instant::now());
                s.magnetic.guides = None;
                s.magnetic.hover_visual = None;
                s.magnetic.drag_visual = None;
                s.magnetic.last_raw = Some(p);
                if let Some(frozen) = s.frozen.as_ref() {
                    s.magnetic
                        .start_pixels(frozen, self.layout.virtual_bounds());
                }
                p
            }
        } else {
            p
        };
        self.press_zone(p);
        let Some(s) = &mut self.session else { return };
        let outcome = s.selection.on_pointer(Pointer::Down(start_pt));
        self.start_loupe_pace(p);
        self.reset_latches();
        self.apply(outcome);
    }

    pub(super) fn on_up(&mut self, p: Point) {
        if self.needs_bound_guard()
            && (self.buffer_drag(DragEvent::Up(p)) || !self.guard_game_input(false))
        {
            return;
        }
        let mods = snip_draw::Mods {
            shift: self.mouse_shift,
        };
        // A stroke first takes the path up to where it ends.
        let inking = self.session.as_ref().is_some_and(|s| {
            s.press == Some(Press::Markup) && s.markup.inking() && s.ink.is_some()
        });
        if inking {
            let time = (self.message_time)();
            self.add_ink(MovePoint { at: p, time }, false);
        }
        // A release past the drag threshold from a press on a lit zone is a drag; within
        // it, a zone remembered unseen at the press is taken as a lit one would be.
        self.let_go_zone(p);
        self.take_unseen_zone(p);
        let Some(s) = &mut self.session else { return };
        s.ink = None;
        let press = s.press.take();
        if press.is_some() {
            flush_trace(&mut s.trace);
        }
        match press {
            Some(Press::Controls(pressed)) => {
                release_looks(&mut s.bar);
                if s.bar.hit(p) != pressed {
                    self.redraw();
                    return;
                }
                let response = s.bar.click(p);
                self.respond(response);
            }
            Some(Press::Markup) => {
                let route = s
                    .markup
                    .route_pointer(&s.selection, p, PointerKind::Up, mods);
                if let Some(bar) = s.markup.shown_toolbar_mut() {
                    release_looks(bar);
                }
                match route {
                    Route::ToTool(effect) => self.drawn(effect, true),
                    Route::ToToolbar(id) => match s.markup.click_toolbar(id, &self.layout) {
                        Some(effect) => {
                            // Made again for the new tool: the pointer is still on it.
                            s.markup.hover(Some(p));
                            self.drawn(effect, true);
                        }
                        // Copy, Save as, Discard.
                        None => self.activate_click(id, self.mouse_shift),
                    },
                    // The release may come with no move before it.
                    Route::ToFlyout(ControlId::Thickness | ControlId::BlurStrength) => {
                        let effect = s.markup.slide(p.x, &self.layout);
                        self.drawn(effect, true);
                    }
                    Route::ToFlyout(ControlId::TextMenu(item)) => {
                        s.markup.close_flyout();
                        self.text_menu_item(item);
                    }
                    Route::ToFlyout(ControlId::RemoveAllRedactions) => {
                        s.markup.close_flyout();
                        self.edit_redactions(|_, doc, _| remove_all_redactions(doc).into());
                    }
                    Route::ToFlyout(id) => {
                        let effect = s.markup.click_flyout(id, p, &self.layout);
                        s.markup.hover(Some(p));
                        self.drawn(effect, true);
                    }
                    // The moves selected the words.
                    Route::ToText => {}
                    Route::Swallowed | Route::ToSelection => self.redraw(),
                }
            }
            Some(Press::Selection) => {
                // A nudge's lens ends with the drag: on the selection that stands, the lens
                // shows only for the arrows' own moves of it.
                s.nudged_until = None;
                let (effective, _) = if s.selection.zone().is_some() {
                    (p, false)
                } else {
                    self.magnetic_snap_point(p, SnapTrigger::Release)
                };
                let Some(s) = &mut self.session else { return };
                s.magnetic.end_drag();
                s.markup
                    .route_pointer(&s.selection, effective, PointerKind::Up, mods);
                log_drag(s.drag.take());
                let outcome = release_selection(s, effective);
                self.reset_latches();
                self.drag_ended(Taker::Input);
                self.apply(outcome);
                self.show_deferred();
            }
            Some(Press::Chip(id)) => {
                chip_look(s, id, ControlState::Normal);
                if chip_at(s, p).and_then(|(_, b)| b) == Some(id) {
                    self.click_chip(id);
                } else {
                    self.redraw();
                }
            }
            Some(Press::Swallowed) | None => {}
        }
    }

    /// The drawing may have changed (`effect`, from Quick markup): what it changed is
    /// marked on every window for its next frame, Undo and Redo follow the history, and the
    /// windows repaint when anything shows differently (always with `repaint`: the toolbar
    /// or a flyout changed too).
    pub(super) fn drawn(&mut self, effect: Effect, repaint: bool) {
        let Some(s) = &mut self.session else { return };
        if effect == Effect::Changed {
            s.markup.refresh_toolbar();
        }
        let dirty = s.markup.take_dirty_parts();
        for w in &mut self.windows {
            for &d in dirty.as_slice() {
                add_part(&mut w.drawing_dirty, d, snip_draw::CHANGED_PARTS);
            }
        }
        let changed = !dirty.as_slice().is_empty();
        drop(dirty);
        let caption = s.markup.take_caption_copy();
        if repaint || effect != Effect::None || changed {
            self.redraw();
        }
        if let Some(text) = caption {
            self.copy_in_place(&text, scan::Confirmation::Caption);
        }
    }

    /// The standing selection goes out as `result` with what is drawn on it. The drawing
    /// is taken only once the capture may go: refused (the program behind is changing),
    /// it stays on the overlay for the next try.
    pub(super) fn commit_selection(
        &mut self,
        region: Region,
        result: impl FnOnce(Region, Option<Document>) -> OverlayResult,
    ) {
        if let Some(token) = self.guard_commit_result()
            && let Some(s) = &mut self.session
        {
            let drawing = capture_drawing(s);
            self.finish_result(result(region, drawing), token);
        }
    }

    /// The right button went down at `p`: in Rectangle and Freeform modes the selection, the
    /// toolbar and any drag of the selection under way go, as when the overlay opened; the
    /// overlay stays open ([`Selection::clear`]). The left button's release then does
    /// nothing. A resize with ink returns to its starting rectangle with the drawing intact.
    /// Otherwise, with something drawn, it takes a second right-click while the first one's
    /// hint shows ([`State::feedback`]), or one while a held-back press's hint does. During
    /// a stroke it drops the stroke. On the bar or the toolbar, while the menu is open, and
    /// during a press on them, it does nothing: they take only the main button.
    pub(super) fn on_right_down(&mut self, p: Point) {
        self.pending_game_pointer = None;
        if !self.allow_pointer_input() {
            return;
        }
        self.cancel_zone_shortcut();
        self.hide_key_tips();
        let Some(s) = &mut self.session else { return };
        if s.press.is_none()
            && !s.is_picker()
            && !over_capture_bar(s, p)
            && let Some(region) = s.selection.region()
            && let Some(effect) = s.markup.caption_context(
                p,
                crate::markup::centre(p),
                region.bounds(),
                &self.layout,
                Some(s.bar.rect),
            )
        {
            s.flyout_focus = None;
            self.hide_tip();
            self.drawn(effect, true);
            return;
        }
        if s.markup.editing_label() {
            return;
        }
        // The selection waits unseen while the colour picker is open.
        if s.is_picker() {
            return;
        }
        match s.press {
            Some(Press::Selection) => {
                if s.is_snip()
                    && s.markup.has_drawing()
                    && let Some((handle, start, _)) = s.selection.adjusting_state()
                    && handle != Handle::Body
                {
                    // End at the press origin, bypassing magnetic snap on the real release.
                    // This restores the original rectangle without touching the drawing.
                    self.hide_hint();
                    self.on_lost_release(start);
                    return;
                }
            }
            Some(Press::Markup) => {
                if s.markup.holds_tool() {
                    let effect = s.markup.cancel();
                    self.drawn(effect, false);
                }
                return;
            }
            None if !s.bar.menu_open() && !over_controls(s, p) => {}
            Some(Press::Controls(_) | Press::Swallowed | Press::Chip(_)) | None => return,
        }
        // In Scan text mode, on a redaction or a word it opens the text menu;
        // elsewhere it starts over as below.
        if s.press.is_none() && self.open_text_menu(p) {
            return;
        }
        let Some(s) = &mut self.session else { return };
        // With something drawn or words found, the first right-click only asks for a second
        // one, so a lone right-click can't lose the work.
        // TODO: observe whether Snipping Tool does the same.
        let starts_over = matches!(s.selection.mode(), Mode::Rectangle | Mode::Freeform)
            && s.selection.region().is_some();
        if starts_over && s.is_snip() && has_work(s) && !s.armed {
            s.start_over = None;
            self.feedback(p, START_OVER_AGAIN_HINT, "right-click");
            return;
        }
        self.hide_hint();
        let Some(s) = &mut self.session else { return };
        let earlier =
            (s.press.is_none() && s.selection.region().is_some()).then(|| s.selection.clone());
        let outcome = s.selection.clear();
        if outcome == Outcome::None {
            return;
        }
        // Starting over starts the drawing over too. Right
        // after it, Ctrl+Z brings back the selection with its drawing and the drawing's
        // whole history; anything else done first lets them go. A right-click that cancels
        // a drag under way clears the drawing as one undo step instead.
        // TODO: observe whether Snipping Tool keeps the drawing.
        let cleared = match earlier {
            Some(selection) => {
                // Words found go with the selection, kept for Ctrl+Z.
                let words = if s.scan.words {
                    Some((self.text.take(), std::mem::take(&mut s.scan)))
                } else {
                    self.text.cancel();
                    s.scan = Scan::default();
                    None
                };
                let markup = s.markup.start_over();
                s.start_over = Some(StartedOver {
                    selection,
                    markup,
                    words,
                });
                Effect::Changed
            }
            None => s.markup.clear_drawing(),
        };
        if s.press.take().is_some() {
            s.nudged_until = None;
            s.magnetic.end_drag();
            s.markup.lost_release(p);
            log_drag(s.drag.take());
            flush_trace(&mut s.trace);
            self.reset_latches();
        }
        self.drawn(cleared, false);
        self.apply(outcome);
        self.show_deferred();
    }

    /// The middle button went down at `p`: it starts nothing on the overlay; with something
    /// drawn, outside the selection it shows the press was held back, as the main button's.
    pub(super) fn on_middle_down(&mut self, p: Point) {
        if !self.allow_pointer_input() {
            return;
        }
        self.cancel_zone_shortcut();
        self.hide_tip();
        self.hide_hint();
        self.hide_key_tips();
        let Some(s) = &mut self.session else { return };
        if s.press.is_none() && holds_back(s, p) {
            s.start_over = None;
            self.held_back(p, "middle");
        }
    }

    /// Best known virtual-desktop pointer position when a press ends without `WM_LBUTTONUP`
    /// (`WM_CAPTURECHANGED` / `WM_CANCELMODE`).
    pub(super) fn lost_release_point(&self) -> Point {
        (self.pointer_now)()
            .or_else(|| self.session.as_ref().and_then(|s| s.last_pointer))
            .unwrap_or(Point { x: 0, y: 0 })
    }

    /// Ends a press whose release never came, with the pointer at `p`: a drag of the selection
    /// ends there, as if released, and so does a stroke; a press on a control clicks nothing.
    pub(super) fn on_lost_release(&mut self, p: Point) {
        self.pending_game_pointer = None;
        self.cursor_fresh.set(false);
        self.let_go_zone(p);
        let Some(s) = &mut self.session else { return };
        s.ink = None;
        let press = s.press.take();
        if press.is_some() {
            flush_trace(&mut s.trace);
        }
        match press {
            Some(Press::Controls(_)) => {
                release_looks(&mut s.bar);
                self.redraw();
            }
            Some(Press::Chip(id)) => {
                chip_look(s, id, ControlState::Normal);
                self.redraw();
            }
            Some(Press::Markup) => {
                if let Some(bar) = s.markup.shown_toolbar_mut() {
                    release_looks(bar);
                }
                let effect = s.markup.lost_release(p);
                self.drawn(effect, true);
            }
            Some(Press::Selection) => {
                s.nudged_until = None;
                s.magnetic.end_drag();
                s.markup.lost_release(p);
                log_drag(s.drag.take());
                let outcome = release_selection(s, p);
                self.reset_latches();
                self.drag_ended(Taker::Input);
                self.apply(outcome);
                self.show_deferred();
            }
            Some(Press::Swallowed) | None => {}
        }
        // SAFETY: plain call; releasing a capture we do not hold does nothing.
        unsafe {
            let _ = ReleaseCapture();
        }
    }
}

/// A drag rejected on release changes the preview even though it selects nothing.
fn release_selection(s: &mut Session, p: Point) -> Outcome {
    let before = s.selection.revision();
    match s.selection.on_pointer(Pointer::Up(p)) {
        Outcome::None if s.selection.revision() != before => Outcome::Redraw,
        outcome => outcome,
    }
}

/// Whether `p` is on the capture bar, its open menu, the toolbar, its flyout or a QR chip
/// (only the first two while the colour picker hides the rest).
pub(super) fn over_controls(s: &Session, p: Point) -> bool {
    over_capture_bar(s, p)
        || (!s.is_picker() && (s.markup.over_controls(p) || chip_at(s, p).is_some()))
}
