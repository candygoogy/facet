//! Pointer, wheel and keys on the picture, toolbar and flyouts.

use super::*;

impl State {
    pub(super) fn mods(wp: WPARAM) -> Mods {
        // MK_SHIFT.
        Mods {
            shift: wp.0 & 0x4 != 0,
        }
    }

    /// The tools place the rotation handle in picture pixels: as many to a DIP as the zoom
    /// and the monitor's scale make.
    pub(super) fn sync_handle_scale(&mut self) {
        let per_dip = self.scale as f32 / 100.0 / self.zoom.factor.max(f32::EPSILON);
        self.markup.update_handle_scale(per_dip);
    }

    /// After each message: the automatic copy, then the frame.
    pub(super) fn after_message(&mut self) {
        self.invalidate_share();
        self.place_frame_panel();
        if self.copying_text.is_some() && !self.markup.scan_text_on() {
            self.dismiss_scan_feedback();
        }
        if let Some(text) = self.markup.take_caption_copy() {
            self.ask_text_copy(&text, CopyConfirmation::Caption);
        }
        self.sync_handle_scale();
        let pressed = self.markup.pressed() || self.crop_drag.is_some();
        let before = self.auto;
        let mut go = self.auto.settle(self.auto_copy, pressed);
        if !go && self.auto_copy && self.copy_back.is_some() && self.auto != before {
            // A newer step while the last one's picture is still on the graphics card (the
            // step made a copy wanted): that picture never reaches the clipboard, this
            // one goes instead.
            go = self.auto.answered();
        }
        // A newer step while a copy is held: the wait starts again, for the newest picture.
        go |= self.copy_due && self.auto != before;
        if go || self.auto != before {
            self.auto_ticket = ClipTicket::now();
            if self
                .saved_copy
                .as_ref()
                .is_some_and(|(revision, _)| *revision != self.markup.doc.revision())
            {
                self.saved_copy = None;
            }
        }
        if go {
            self.auto_copy_soon();
        }
        if self.automation.is_some() {
            self.sync_automation();
        }
        self.schedule();
        self.wheeled = false;
    }

    pub(super) fn press(&mut self) {
        self.pressing = true;
        if self.show {
            // SAFETY: our window, on its thread.
            unsafe { SetCapture(self.hwnd) };
            if self.press_boost.is_none() {
                self.press_boost = snip_render::ClockBoost::start();
            }
        }
    }

    pub(super) fn release(&mut self) {
        self.pressing = false;
        self.press_boost = None;
        self.pacer.disarm_cooldown();
        self.note_burst_settled();
        if let Some(trace) = &mut self.trace {
            trace.flush();
        }
        if self.show {
            self.releasing = true;
            // SAFETY: plain call; it sends WM_CAPTURECHANGED, which `releasing` marks ours.
            let _ = unsafe { ReleaseCapture() };
            self.releasing = false;
        }
    }

    /// The capture went elsewhere mid-press (another window took it, Alt+Tab): what the
    /// press was doing is dropped.
    pub(super) fn capture_lost(&mut self) {
        let pressed = std::mem::take(&mut self.pressing);
        self.spot_cancel();
        if !pressed && !self.markup.pressed() {
            return;
        }
        self.press_boost = None;
        self.pacer.disarm_cooldown();
        if let Some(id) = self.scan.chip_press.take() {
            self.chip_look(id, ControlState::Normal);
        }
        let e = self.markup.capture_lost();
        self.auto.note(e);
        if let Some(d) = self.crop_drag.take() {
            self.crop = Some(d.original);
        }
        self.pan_drag = None;
        if let Some(k) = &mut self.picker {
            k.pressed = false;
        }
        self.markup.refresh_toolbar();
        self.unpress_buttons(None);
    }

    /// Ends any press under way as a lost capture does, and lets go of the capture: before
    /// a modal dialog, whose loop takes the capture while this window's state is busy (so
    /// its WM_CAPTURECHANGED never reaches [`State::capture_lost`]), and on a lost release.
    pub(super) fn end_press(&mut self) {
        if !self.pressing && !self.markup.pressed() {
            return;
        }
        self.capture_lost();
        self.release();
    }

    pub(super) fn left_down(&mut self, p: Point, mods: Mods) {
        self.note_trace_input();
        self.hide_tooltip();
        self.row_focus = None;
        self.flyout_focus = None;
        if self.pressing {
            return;
        }
        if !self.markup.keeps_label(p, self.picture_at(p)) {
            self.auto.note(self.markup.finish_label(true));
        }
        // The colour picker's bar, as on the overlay: a press anywhere else while its menu is
        // open only closes the menu; one on the bar acts on release.
        if let Some(k) = &mut self.picker
            && k.bar.menu_open()
            && !over_bar(&k.bar, p)
        {
            k.bar.click(p);
            return;
        }
        let on_controls = self.markup.over_controls(p);
        let flyout_open = self.markup.flyout.is_some();
        // Pressing a panel control takes over from keyboard placement.
        // Toolbar commands decide what to do with the light on release.
        if on_controls
            && let Some(f) = &self.markup.flyout
            && matches!(f.kind, FlyoutKind::Spotlight(_))
            && f.rect.contains(p)
        {
            self.spot_cancel();
        }
        if !on_controls && self.spot_down(p, mods.shift) {
            return;
        }
        if !on_controls
            && !flyout_open
            && let Some(k) = &mut self.picker
            && over_bar(&k.bar, p)
        {
            k.pressed_on = k.bar.hit(p);
            if let Some(id) = k.pressed_on
                && let Some(c) = k.bar.controls.iter_mut().find(|c| c.id == id)
                && c.state != ControlState::Checked
            {
                c.state = ControlState::Pressed;
            }
            k.pressed = true;
            self.press();
            return;
        }
        // A QR chip, under the controls: its buttons act on release.
        if !on_controls
            && !self.markup.caption_menu_open()
            && let Some((_, button)) = self.chip_at(p)
        {
            self.markup.close_flyout();
            self.scan.chip_press = button;
            if let Some(id) = button {
                self.chip_look(id, ControlState::Pressed);
            }
            self.press();
            return;
        }
        // The crop rectangle's handles, under the controls.
        if self.crop.is_some() && !on_controls {
            if self.markup.close_flyout() {
                return;
            }
            if let (Some(on_screen), Some(original)) = (self.crop_on_screen(), self.crop) {
                let reach = self.px(8.0);
                if let Some(handle) = crop_handle_at(on_screen, p, reach) {
                    self.crop_drag = Some(CropDrag {
                        handle,
                        from: self.picture_at(p),
                        original,
                    });
                    self.press();
                }
            }
            return;
        }
        // The colour picker picks on the picture (a press while a flyout is open only closes
        // it, as for every tool).
        if self.markup.tools.tool() == Tool::ColorPicker && !on_controls && !flyout_open {
            if self.on_picture(p) {
                self.pick(p);
            }
            return;
        }
        let at = self.picture_at(p);
        let on_picture = self.on_picture(p);
        if on_picture && !mods.shift {
            self.markup.check_text_click(p, at, &self.layout);
        }
        let route = self
            .markup
            .route_canvas(p, at, on_picture, PointerKind::Down, mods);
        self.press();
        // Never on a window that does not show (tests): the history is the real pointer's.
        self.ink = (self.show && self.markup.inking()).then(|| {
            InkTrail::new(MovePoint {
                at: self.to_screen(p),
                time: snip_win::message_time(),
            })
        });
        match route {
            Route::ToTool(e) => self.auto.note(e),
            Route::ToToolbar(id) => {
                if let Some(bar) = self.markup.shown_toolbar_mut()
                    && let Some(c) = bar.controls.iter_mut().find(|c| c.id == id)
                    && c.state != ControlState::Checked
                {
                    c.state = ControlState::Pressed;
                }
            }
            Route::ToFlyout(id @ (ControlId::Thickness | ControlId::BlurStrength)) => {
                self.click_flyout(id, p);
            }
            Route::ToFlyout(ControlId::ZoomLevel) => self.zoom_slide(p.x),
            Route::ToFlyout(ControlId::SpotItem(
                item @ (snip_render::SpotItem::Dim | snip_render::SpotItem::Blur),
            )) => self.spot_item(item, p),
            Route::ToFlyout(ControlId::FrameItem(item @ snip_render::FrameItem::Slider(_))) => {
                self.frame_item(item, p)
            }
            Route::ToText => self.select_words(p, true),
            Route::ToFlyout(_) | Route::ToSelection | Route::Swallowed => {}
        }
    }

    pub(super) fn pan_to(&mut self, from: Point, pan: PointF, p: Point) {
        let to = PointF {
            x: pan.x + (p.x - from.x) as f32,
            y: pan.y + (p.y - from.y) as f32,
        };
        if to != self.pan {
            self.set_view(self.zoom, to);
        }
    }

    fn crop_to(&mut self, d: CropDrag, p: Point) {
        let now = self.picture_at(p);
        let dx = (now.x - d.from.x).round() as i32;
        let dy = (now.y - d.from.y).round() as i32;
        self.crop = Some(drag_crop(d.original, d.handle, dx, dy, self.full()));
    }

    /// `buttons` is the message's MK_ flags.
    pub(super) fn mouse_move(&mut self, p: Point, mods: Mods, buttons: usize) {
        self.note_trace_input();
        let held = if self.pan_drag.is_some() {
            MK_MBUTTON
        } else {
            MK_LBUTTON
        };
        if (self.pressing || self.markup.pressed()) && buttons & held == 0 {
            // The release went elsewhere: a modal dialog or another window took the capture
            // while this one could not hear it. As for a lost capture, the press is dropped
            // (the overlay's handle_move does the same).
            self.end_press();
        }
        if !self.tracking_leave && self.show {
            self.tracking_leave = track_leave(self.hwnd);
        }
        if let Some((from, pan)) = self.pan_drag {
            self.pan_to(from, pan, p);
            return;
        }
        if let Some(d) = self.crop_drag {
            self.crop_to(d, p);
            return;
        }
        if self.mouse_light() {
            self.spot_move(Some(p));
            return;
        }
        if self.markup.inking() && self.ink.is_some() {
            self.add_ink(p, mods);
            return;
        }
        if self.markup.pressed() {
            let at = self.picture_at(p);
            match self
                .markup
                .route_canvas(p, at, false, PointerKind::Move, mods)
            {
                Route::ToTool(e) => self.auto.note(e),
                Route::ToFlyout(ControlId::Thickness | ControlId::BlurStrength) => {
                    let e = self.markup.slide(p.x, &self.layout);
                    self.auto.note(e);
                }
                Route::ToFlyout(ControlId::ZoomLevel) => self.zoom_slide(p.x),
                Route::ToFlyout(ControlId::SpotItem(
                    item @ (snip_render::SpotItem::Dim | snip_render::SpotItem::Blur),
                )) => self.spot_item(item, p),
                Route::ToFlyout(ControlId::FrameItem(item @ snip_render::FrameItem::Slider(_))) => {
                    self.frame_item(item, p)
                }
                Route::ToText => self.select_words(p, false),
                _ => {}
            }
            return;
        }
        if self.pressing {
            // A press on a QR chip: nothing follows the pointer.
            return;
        }
        // Nothing held: hover, the tooltip's wait, the colour picker's magnifier.
        self.markup.hover(Some(p));
        if self.spotting() {
            self.spot_move(Some(p));
        }
        let on_markup = self.markup.over_controls(p);
        // The picker's bar, under the flyouts; no tooltip while its menu is open.
        let on_picker = self.picker.as_mut().and_then(|k| {
            k.bar.hover((!on_markup).then_some(p));
            (!on_markup && !k.bar.menu_open())
                .then(|| k.bar.hit(p))
                .flatten()
        });
        // A QR chip's button looks hovered, unless the toolbar or the flyout lies over it.
        self.scan.shared.chip_hover = (!self.over_controls(p))
            .then(|| self.chip_at(p).and_then(|(_, b)| b))
            .flatten();
        let word_at = (self.markup.scan_text_on()
            && self.crop.is_none()
            && !self.over_controls(p)
            && self.chip_at(p).is_none()
            && self.on_picture(p))
        .then(|| self.picture_at(p));
        self.scan.shared.hover(&self.text, word_at);
        let on = self
            .markup
            .control_tip_at(p)
            .or_else(|| on_picker.map(TipTarget::Bar))
            .or_else(|| self.scan.shared.chip_hover.map(TipTarget::Chip))
            .or_else(|| {
                if self.markup.editing_label() && !self.over_controls(p) {
                    self.markup.grip_tip_at(p, self.picture_at(p))
                } else {
                    None
                }
            });
        if self.tip_warm.is_some_and(|r| !r.contains(p)) {
            self.tip_warm = None;
        }
        if on != self.resting {
            // Between buttons the bar stays warm.
            let warm = self.tip_warm;
            self.hide_tooltip();
            self.tip_warm = warm;
            self.resting = on;
            if on == Some(TipTarget::Markup(ControlId::ColorPick)) {
                self.prepare_picker();
            }
            if on.is_some() && warm.is_some() {
                // A tooltip showed on this bar: the next one replaces it at once.
                self.show_tooltip();
            } else if on.is_some() {
                let wait = Duration::from_millis(self.hover_time_ms.into());
                let after = self.frame_now() + wait;
                self.tooltip_after = self.arm_timer(TOOLTIP_TIMER, wait).then_some(after);
            }
        }
        let picking = self.markup.tools.tool() == Tool::ColorPicker;
        if !picking {
            self.painted = None;
        }
        if picking && self.on_picture(p) && !self.over_controls(p) {
            let at = self.picture_at(p);
            let px = Point {
                x: at.x.floor() as i32,
                y: at.y.floor() as i32,
            };
            let bounds = self.client_rect();
            let (pixels, origin) = self.painted(px);
            let mut cells = cells_around(&pixels, origin, px);
            // Only the loupe needs opaque swatches. Leave empty cells clear.
            for cell in cells.bgra.as_chunks_mut::<4>().0 {
                if matches!(cell[3], 1..=254) {
                    *cell = picker_colour(*cell);
                }
            }
            if self.magnifier.is_none() {
                self.magnifier_fade.enter(self.frame_now(), Duration::ZERO);
            }
            self.magnifier = Some((magnifier(p, bounds, self.scale), cells));
        } else {
            self.hide_magnifier();
        }
        self.show_live();
    }

    pub(super) fn left_up(&mut self, p: Point, mods: Mods) {
        self.note_trace_input();
        if self.mouse_light() {
            self.spot_up(p, mods.shift);
            return;
        }
        if let Some(d) = self.crop_drag.take() {
            self.crop_to(d, p);
            self.release();
            return;
        }
        if let Some(k) = &mut self.picker
            && std::mem::take(&mut k.pressed)
        {
            for c in &mut k.bar.controls {
                if c.state == ControlState::Pressed {
                    c.state = ControlState::Normal;
                }
            }
            let response = if k.bar.hit(p) == k.pressed_on {
                k.bar.click(p)
            } else {
                BarResponse::Ignored
            };
            k.bar.hover(Some(p));
            self.release();
            if let BarResponse::Activated(id) = response {
                self.picker_act(id);
            }
            return;
        }
        if let Some(id) = self.scan.chip_press.take() {
            self.release();
            self.chip_look(id, ControlState::Normal);
            if self.chip_at(p).and_then(|(_, b)| b) == Some(id) {
                self.click_chip(id);
            }
            return;
        }
        if !self.markup.pressed() {
            if self.pressing && self.pan_drag.is_none() {
                self.release();
            }
            return;
        }
        if self.markup.inking() && self.ink.is_some() {
            // The stroke first takes the path up to where it ends.
            self.add_ink(p, mods);
        }
        self.ink = None;
        let at = self.picture_at(p);
        let route = self
            .markup
            .route_canvas(p, at, false, PointerKind::Up, mods);
        self.release();
        self.unpress_buttons(Some(p));
        match route {
            Route::ToTool(e) => self.auto.note(e),
            Route::ToToolbar(id) => self.click_toolbar(id, mods.shift),
            Route::ToFlyout(ControlId::ZoomLevel) => self.zoom_slide(p.x),
            Route::ToFlyout(id) => {
                self.click_flyout(id, p);
                if let Some(active) = &mut self.spot {
                    active.slider = false;
                }
            }
            Route::ToSelection | Route::ToText | Route::Swallowed => {}
        }
        self.markup.refresh_toolbar();
        self.unpress_buttons(Some(p));
    }

    /// Adds to the stroke the pointer's positions up to the move message's `p` (window
    /// pixels), oldest first ([`InkTrail::take`]).
    fn add_ink(&mut self, p: Point, mods: Mods) {
        let origin = self.to_screen(Point { x: 0, y: 0 });
        let m = MovePoint {
            at: self.to_screen(p),
            time: snip_win::message_time(),
        };
        // Out of the window while its positions are routed (they are borrowed from it).
        let Some(mut ink) = self.ink.take() else {
            return;
        };
        for &q in ink.take(m, false, snip_win::move_history_into) {
            let q = Point {
                x: q.x - origin.x,
                y: q.y - origin.y,
            };
            let at = self.picture_at(q);
            if let Route::ToTool(e) =
                self.markup
                    .route_canvas(q, at, false, PointerKind::Move, mods)
            {
                self.auto.note(e);
            }
        }
        self.ink = Some(ink);
    }

    /// `p` (window pixels) in screen pixels.
    pub(super) fn to_screen(&self, p: Point) -> Point {
        let mut pt = POINT { x: p.x, y: p.y };
        // SAFETY: our window; `pt` is a live local.
        let _ = unsafe { ClientToScreen(self.hwnd, &mut pt) };
        Point { x: pt.x, y: pt.y }
    }

    /// Buttons left pressed go back to rest, or hovered under `p`.
    fn unpress_buttons(&mut self, p: Option<Point>) {
        if let Some(bar) = self.markup.shown_toolbar_mut() {
            for c in &mut bar.controls {
                if c.state == ControlState::Pressed {
                    c.state = ControlState::Normal;
                }
            }
        }
        self.markup.hover(p);
    }

    pub(super) fn right_up(&mut self, p: Point) {
        self.hide_tooltip();
        self.row_focus = None;
        self.flyout_focus = None;
        if self.mouse_light() {
            return self.spot_cancel();
        }
        self.leave_spot();
        if self.markup.holds_tool() {
            // The right button during a stroke drops it, as on the overlay.
            let e = self.markup.cancel();
            self.auto.note(e);
            return;
        }
        if !self.pressing
            && self.crop.is_none()
            && (self.markup.editing_label() || self.on_picture(p))
            && let Some(e) = self.markup.caption_context(
                p,
                self.picture_at(p),
                self.markup.doc.crop().unwrap_or(self.full()),
                &self.layout,
                None,
            )
        {
            self.auto.note(e);
            return;
        }
        if self.pressing || self.crop.is_some() || !self.on_picture(p) {
            return;
        }
        // In Scan text mode, on a word or a redaction: the text menu.
        if self.open_text_menu(p) {
            return;
        }
        let kind = self.context_kind();
        let anchor = Rect::pixel(p);
        self.markup.show_flyout(kind, anchor, &self.layout);
    }

    /// A wheel message at `now`: a zoom (Ctrl) about the pointer or a scroll, at once. A
    /// zoom still gliding stops where it shows, and the wheel starts from there.
    pub(super) fn wheel(&mut self, horizontal: bool, wp: WPARAM, lp: LPARAM, now: Instant) {
        self.note_trace_input();
        let delta = i32::from(((wp.0 >> 16) & 0xffff) as u16 as i16);
        if !horizontal && self.markup.format_wheel(delta) {
            self.hide_tooltip();
            return;
        }
        if matches!(self.resting, Some(TipTarget::Grip(..))) {
            self.hide_tooltip();
        }
        let keys = wp.0 & 0xffff;
        // The wheel's position is in screen coordinates.
        let at = client_point(lp);
        let mut pt = POINT { x: at.x, y: at.y };
        // SAFETY: our window; `pt` is a live local.
        let _ = unsafe { ScreenToClient(self.hwnd, &mut pt) };
        let ctrl = keys & 0x8 != 0;
        if !ctrl && !horizontal && self.spot_wheel(Point { x: pt.x, y: pt.y }, delta) {
            return;
        }
        self.wheeled = true;
        if self.zoom_glide.is_some() {
            (self.zoom, self.pan) = self.shown_view_at(now);
            self.zoom_glide = None;
            self.parts.push(self.canvas());
            self.sync_zoom_slider();
        }
        if self.show {
            // Never on a window that does not show (tests): no timer settles it there.
            if self.arm_timer(WHEEL_TIMER, WHEEL_SETTLE) {
                self.wheeling = true;
                self.wheel_until = now + WHEEL_SETTLE;
            } else if std::mem::take(&mut self.wheeling) {
                // A failed restart must not strand the picture in linear interpolation.
                self.parts.push(self.canvas());
            }
        }
        if ctrl && !horizontal {
            let n = notches(&mut self.wheel_rest, delta);
            if n != 0 {
                self.zoom_by(
                    n,
                    PointF {
                        x: pt.x as f32,
                        y: pt.y as f32,
                    },
                );
            }
            return;
        }
        let step = self.px(SCROLL_DIP) as f32 * delta as f32 / 120.0;
        let sideways = horizontal || keys & 0x4 != 0;
        let pan = if sideways {
            // WM_MOUSEHWHEEL: positive is to the right, so the picture moves left.
            let sign = if horizontal { -1.0 } else { 1.0 };
            PointF {
                x: self.pan.x + sign * step,
                y: self.pan.y,
            }
        } else {
            PointF {
                x: self.pan.x,
                y: self.pan.y + step,
            }
        };
        self.set_view(self.zoom, pan);
        // The tile three notches ahead, made by the time it shows. One at a time and up to
        // 4096 pixels wide: 66 MiB. Kept when the wheel stops short of it, for going on.
        if !sideways
            && step != 0.0
            && let Some(image) = &self.image
            && image.is_tiled()
            && image.size().w <= 4096
        {
            let canvas = self.canvas();
            let lead = 3 * self.px(SCROLL_DIP);
            let edge = if step < 0.0 {
                canvas.bottom + lead
            } else {
                canvas.top - lead
            };
            let y = self
                .view()
                .to_picture(PointF {
                    x: 0.0,
                    y: edge as f32,
                })
                .y;
            let part = self.visible();
            if (part.top as f32..part.bottom as f32).contains(&y) {
                image.prepare_row(y as u32);
            }
        }
    }

    pub(super) fn key(&mut self, k: EditorKey) {
        self.auto.note(self.markup.finish_label(true));
        let cropping = self.crop.is_some();
        match k {
            EditorKey::Escape => {
                if self.spotting() {
                    return self.leave_spot();
                }
                if self.markup.close_flyout() {
                    self.markup.refresh_toolbar();
                } else if self.picker.is_some() {
                    // The picker's bar: its menu closes, else Back.
                    self.picker_key(VK_ESCAPE.0, false, false);
                } else if self.markup.holds_tool() {
                    let e = self.markup.cancel();
                    self.auto.note(e);
                } else if cropping {
                    self.end_crop(false);
                } else if self.markup.scan_text_on() {
                    // Scan text mode ends, its words and a scan under way with it.
                    self.drop_scan();
                }
            }
            EditorKey::Enter if cropping => self.end_crop(true),
            EditorKey::Enter => {
                if self.markup.flyout.is_none() {
                    self.picker_key(VK_RETURN.0, false, false);
                }
            }
            _ if cropping => {}
            // With words selected, Ctrl+C copies them (Copy selected text).
            EditorKey::Copy
                if self.markup.scan_text_on() && self.scan.shared.selected.is_some() =>
            {
                self.copy_selected_text();
            }
            EditorKey::Copy => {
                self.finish_drag();
                self.copy_by_hand(false);
            }
            EditorKey::SelectAll => {
                if self.markup.scan_text_on() {
                    self.select_all_words();
                }
            }
            EditorKey::SaveAs => {
                self.finish_drag();
                self.save_as(Saving::Background);
            }
            EditorKey::Pin if self.pins => {
                self.finish_drag();
                self.requests.push(EditorRequest::Pin);
            }
            EditorKey::Pin => {}
            EditorKey::Undo => self.history(true),
            EditorKey::Redo => self.history(false),
            EditorKey::Blur | EditorKey::Select => {
                self.leave_spot();
                let effect = if k == EditorKey::Blur {
                    self.markup.choose_blur(&self.layout)
                } else {
                    self.markup.choose_select(&self.layout)
                };
                if let Some(e) = effect {
                    self.auto.note(e);
                }
            }
            EditorKey::Fit => self.glide(State::fit),
            EditorKey::ZoomIn => self.glide(|s| s.zoom_by(1, s.canvas_centre())),
            EditorKey::ZoomOut => self.glide(|s| s.zoom_by(-1, s.canvas_centre())),
            EditorKey::Delete => {
                if self.markup.delete_selected() {
                    self.auto.note(Effect::Changed);
                    self.markup.refresh_toolbar();
                }
            }
        }
    }

    /// A tool's drag under way ends where it last went, as one undo step, before a copy or
    /// a save, so the output holds it.
    pub(super) fn finish_drag(&mut self) {
        if self.dragging_light() {
            self.end_light(None, false, true);
        }
        let e = self.markup.finish_drag();
        if e == Effect::Changed {
            self.markup.refresh_toolbar();
        }
        self.auto.note(e);
    }

    /// Undo (`back`) or redo; a step that changed the crop shows the new part fitted.
    pub(super) fn history(&mut self, back: bool) {
        if self.dragging_light() {
            self.spot_cancel();
            return;
        }
        let crop = self.markup.doc.crop();
        let old_spot = self.markup.doc.spotlight().cloned();
        let old = self.markup.doc.frame().cloned();
        let now = Instant::now();
        let before = self.frame_before(now);
        let e = if back {
            self.markup.undo()
        } else {
            self.markup.redo()
        };
        self.markup.refresh_toolbar();
        self.auto.note(e);
        if self.markup.doc.crop() != crop {
            self.crop_changed(crop);
        } else if old_spot.as_ref() != self.markup.doc.spotlight() {
            self.spot_history(false);
        } else if old.as_ref() != self.markup.doc.frame() {
            self.frame_history(before, now);
        }
    }

    /// An undo or redo changed the crop from `old`: the view glides to the new part
    /// fitted, and the words of the old one go.
    fn crop_changed(&mut self, old: Option<Rect>) {
        self.drop_scan();
        let now = Instant::now();
        let from = self.shown_view_at(now);
        let origin = match self.crop {
            Some(_) => self.full(),
            None => old.unwrap_or_else(|| self.full()),
        };
        self.fit();
        self.glide_from(from, origin, now);
    }

    pub(super) fn click_toolbar(&mut self, id: ControlId, shift: bool) {
        if self.spotting() && id != ControlId::Spotlight {
            match id {
                ControlId::Undo | ControlId::Redo if self.dragging_light() => {
                    return self.history(id == ControlId::Undo);
                }
                ControlId::Copy | ControlId::SaveAs | ControlId::Share => self.finish_drag(),
                _ => {}
            }
            self.leave_spot();
        }
        if !matches!(id, ControlId::AddText | ControlId::Undo | ControlId::Redo) {
            self.auto.note(self.markup.finish_label(true));
        }
        match id {
            ControlId::Crop => self.start_crop(),
            ControlId::CropApply => self.end_crop(true),
            ControlId::CropCancel => self.end_crop(false),
            // A toggle: a second click ends Scan text mode.
            ControlId::ScanText if self.markup.scan_text_on() => self.leave_scan_text(),
            ControlId::ScanText => self.start_scan(),
            ControlId::CopyAllText => self.copy_all_text(),
            ControlId::CopySelectedText => self.copy_selected_text(),
            ControlId::QuickRedact => {
                self.markup.close_flyout();
                self.quick_redact();
            }
            ControlId::ColorPick => {
                // As a drawing tool does, the colour picker ends Scan text mode.
                self.markup.set_scan_text(false);
                self.markup.close_flyout();
                // Chosen again it has no flyout: picking goes on.
                if self.markup.tools.tool() != Tool::ColorPicker {
                    self.open_picker();
                }
            }
            ControlId::Spotlight => self.toggle_spot(),
            ControlId::Undo | ControlId::Redo if self.framing.is_some() || self.spot.is_some() => {
                self.markup.close_flyout();
                self.history(id == ControlId::Undo);
            }
            ControlId::Frame if self.markup.doc.frame().is_some() || self.frame_loading() => {
                self.toggle_flyout(FlyoutKind::Frame(self.frame_panel()));
            }
            ControlId::Frame => {
                self.markup.close_flyout();
                self.frame_item(snip_render::FrameItem::Toggle, Point { x: 0, y: 0 });
            }
            ControlId::Zoom => self.toggle_flyout(FlyoutKind::Zoom),
            ControlId::More => self.toggle_flyout(FlyoutKind::More {
                save: self.file.is_some(),
                pin: self.pins,
            }),
            ControlId::SaveAs => {
                self.markup.close_flyout();
                self.save_as(Saving::Background);
            }
            ControlId::Copy => {
                self.markup.close_flyout();
                self.copy_by_hand(self.markup.copy_as_png_file(shift));
            }
            ControlId::Share => self.request_share(),
            _ => {
                let crop = self.markup.doc.crop();
                if let Some(e) = self.markup.click_toolbar(id, &self.layout) {
                    self.auto.note(e);
                }
                if self.markup.doc.crop() != crop {
                    self.crop_changed(crop);
                }
            }
        }
    }

    pub(super) fn expand_frame(&mut self) {
        self.leave_spot();
        self.markup
            .open_flyout_of(FlyoutKind::Frame(self.frame_panel()), &self.layout);
    }

    pub(super) fn toggle_frame(&mut self) {
        if self.spotting() {
            self.leave_spot();
            self.markup.close_flyout();
            self.flyout_focus = None;
        }
        self.auto.note(self.markup.finish_label(true));
        self.frame_item(snip_render::FrameItem::Toggle, Point { x: 0, y: 0 });
    }

    pub(super) fn toggle_flyout(&mut self, kind: FlyoutKind) {
        let same = self
            .markup
            .flyout
            .as_ref()
            .is_some_and(|f| std::mem::discriminant(&f.kind) == std::mem::discriminant(&kind));
        if same {
            self.markup.close_flyout();
        } else {
            self.markup.open_flyout_of(kind, &self.layout);
            self.sync_zoom_slider();
        }
    }

    pub(super) fn click_flyout(&mut self, id: ControlId, p: Point) {
        let close = |s: &mut State| {
            s.markup.close_flyout();
        };
        match id {
            ControlId::SpotItem(item) => self.spot_item(item, p),
            ControlId::FrameItem(item) => self.frame_item(item, p),
            ControlId::ZoomIn => {
                close(self);
                self.glide(|s| s.zoom_by(1, s.canvas_centre()));
            }
            ControlId::ZoomOut => {
                close(self);
                self.glide(|s| s.zoom_by(-1, s.canvas_centre()));
            }
            ControlId::ZoomFit => {
                close(self);
                self.glide(State::fit);
            }
            ControlId::ZoomActual => {
                close(self);
                self.glide(|s| {
                    let (z, pan) = s.zoom.set(1.0, s.canvas_centre(), s.pan);
                    s.set_view(z, pan);
                });
            }
            ControlId::MoreSave => {
                close(self);
                self.save_over_file(Saving::Background);
            }
            ControlId::MorePin => {
                close(self);
                self.requests.push(EditorRequest::Pin);
            }
            ControlId::MoreFolder => {
                close(self);
                self.requests.push(EditorRequest::OpenFolder);
            }
            ControlId::MoreSettings => {
                close(self);
                self.requests.push(EditorRequest::OpenSettings);
            }
            ControlId::MenuCopy | ControlId::MenuCopyPngFile => {
                close(self);
                self.copy_by_hand(id == ControlId::MenuCopyPngFile);
            }
            ControlId::MenuSaveAs => {
                close(self);
                self.save_as(Saving::Background);
            }
            ControlId::MenuDelete => {
                close(self);
                if self.markup.delete_selected() {
                    self.auto.note(Effect::Changed);
                    self.markup.refresh_toolbar();
                }
            }
            ControlId::MenuUndo => {
                close(self);
                self.history(true);
            }
            ControlId::MenuRedo => {
                close(self);
                self.history(false);
            }
            ControlId::TextMenu(item) => {
                close(self);
                self.text_menu_item(item);
            }
            ControlId::RemoveAllRedactions => {
                close(self);
                self.edit_redactions(|_, doc, _| remove_all_redactions(doc).into());
            }
            _ => {
                let e = self.markup.click_flyout(id, p, &self.layout);
                self.auto.note(e);
            }
        }
    }
}
