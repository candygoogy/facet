//! Crop and the colour picker.

use super::*;

/// HEX and RGB show the colour at full opacity, even on translucent artwork.
pub(super) fn picker_colour(pixel: [u8; 4]) -> [u8; 4] {
    let [b, g, r, _] = snip_output::encode::unpremultiply(pixel);
    [b, g, r, 255]
}

/// What the colour picker's painted pixels were made from (`State::painted`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PaintedKey {
    revision: u64,
    crop: Option<Rect>,
}

/// The colour picker's bar while the picker is the tool: the overlay's own bar
/// ([`editor_picker_bar`]), under the command row.
pub(super) struct PickerBar {
    pub(super) bar: Bar,
    /// The button with the keyboard focus (Tab).
    pub(super) focus: Option<ControlId>,
    /// The tool chosen before the picker, which Back (and Esc) returns to.
    back: Tool,
    /// The main button went down on the bar: it acts on release ([`Bar::click`]), over the
    /// button it went down on.
    pub(super) pressed: bool,
    pub(super) pressed_on: Option<ControlId>,
    /// Its buttons' blends and its menu's reveal, as on the overlay.
    pub(super) motion: BarAnimations,
}

impl State {
    pub(super) fn start_crop(&mut self) {
        self.stop_frame_motion();
        // The words stay until the crop changes the picture ([`State::end_crop`]).
        self.markup.set_scan_text(false);
        let e = self.markup.choose_tool(Tool::Crop);
        self.auto.note(e);
        self.markup.set_row(self.scale, self.client.w as i32);
        // The whole picture glides into view round the crop, which stays where it showed;
        // its marks and the dim come in meanwhile.
        self.glide(|s| {
            s.crop = Some(s.markup.doc.crop().unwrap_or_else(|| s.full()));
            s.fit();
        });
        self.crop_motion.set(true, Instant::now());
    }

    /// Leaves the crop tool, applying the rectangle (`apply`, Enter or Apply: one undo
    /// step if it changed) or not (Esc or Cancel).
    pub(super) fn end_crop(&mut self, apply: bool) {
        let now = Instant::now();
        let (from, origin) = (self.shown_view_at(now), self.visible());
        let Some(r) = self.crop.take() else { return };
        self.crop_drag = None;
        // Its marks and the dim fade out where the rectangle glides.
        self.crop_gone = Some(r);
        self.crop_motion.set(false, now);
        // Recognised before the crop, or still being recognised: dropped.
        self.drop_scan();
        if apply {
            let new = (r != self.full()).then_some(r);
            if self.markup.doc.set_crop(new) {
                self.auto.note(Effect::Changed);
            } else if new != self.markup.doc.crop() {
                self.show_toast(
                    ToastKind::Problem,
                    "This crop is too large with the current frame".into(),
                );
            }
        }
        let e = self.markup.choose_tool(Tool::Select);
        self.auto.note(e);
        self.markup.set_row(self.scale, self.client.w as i32);
        // The part kept glides to fill the window.
        self.fit();
        self.glide_from(from, origin, now);
    }

    /// The colour picker becomes the tool: its bar (the overlay's) under the command row,
    /// with no colour yet, and the magnifier at the pointer over the picture
    /// ([`State::mouse_move`]). Back returns to the tool chosen before.
    pub(super) fn open_picker(&mut self) {
        let back = self.markup.tools.tool();
        let e = self.markup.choose_tool(Tool::ColorPicker);
        self.auto.note(e);
        self.picked = [0; 4];
        // What was made ahead for its bar, if it still shows what lies under the bar now.
        let bar = self.new_picker_bar();
        let ready = self.picker_ready.take() == Some(self.picker_ready_key(&bar));
        if !ready && self.picker_leaving.is_none() {
            self.picker_scene = None;
        }
        self.picker_opened = Some((Instant::now(), ready));
        self.picker = Some(PickerBar {
            bar,
            focus: None,
            back,
            pressed: false,
            pressed_on: None,
            motion: self
                .picker_leaving
                .take()
                .unwrap_or_else(|| BarAnimations::new(self.animations)),
        });
        info!(?back, "editor: colour picker");
    }

    /// What decides what [`State::prepare_picker`] makes for `bar`: where it is, what lies
    /// under it (the canvas, the drawing, Scan text's highlights and chips), the theme and
    /// the acrylic.
    fn picker_ready_key(&self, bar: &Bar) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let area = self.picker_scene_area_of(bar);
        (bar.rect, bar.menu.rect, area).hash(&mut h);
        area.map(|a| self.canvas_key(a)).hash(&mut h);
        self.markup.revision().hash(&mut h);
        (
            self.shown_words().map(|_| self.scan.shared.revision),
            self.chips_print().map(|c| c.hash),
        )
            .hash(&mut h);
        (self.acrylic, self.dark, self.accent, self.built_on).hash(&mut h);
        h.finish()
    }

    /// The pointer came to the colour picker's button: what its bar's first frame needs is
    /// made now, before the click, so that frame only paints (as the overlay makes its
    /// picker's bar when it opens): the picture of the canvas under the bar and its format
    /// menu (their acrylic), their blurred backdrops and shadows, and the layer the bar's
    /// entrance fades in. Made once while it holds ([`State::picker_ready_key`]); nothing
    /// while the picker is open or its bar still fades out (it has all that already).
    pub(super) fn prepare_picker(&mut self) {
        if self.picker.is_some() || self.picker_leaving.is_some() {
            return;
        }
        let client = self.client_rect();
        // As it opens: no colour yet.
        let mut bar = editor_picker_bar(
            client,
            self.scale,
            [0; 4],
            self.picker_format,
            self.picker_copy_on_click,
        );
        let key = self.picker_ready_key(&bar);
        if self.picker_ready == Some(key) {
            return;
        }
        let started = Instant::now();
        self.picker_scene = None;
        if self.acrylic
            && let Some(area) = self.picker_scene_area_of(&bar)
        {
            self.paint_picker_scene(area);
        }
        let behind = self.picker_scene.as_ref().map(FlyoutScene::behind);
        let Some(target) = self.target.as_mut() else {
            return;
        };
        let nowhere = RectF {
            left: 0.0,
            top: 0.0,
            right: 0.0,
            bottom: 0.0,
        };
        let (dark, accent) = (self.dark, self.accent);
        let backdrop = &self.picker_backdrop;

        let reach = dip_to_px(SHADOW_REACH_DIP, self.scale);
        let place = RectF::from(bar.rect.grow(reach));
        let prepared = target.begin().and_then(|mut p| {
            // Its entrance fades in a layer: one at its place, fully transparent, so
            // Direct2D has the layer's surface before the first frame needs it. Nothing
            // shows.
            p.clip(place, |p| {
                p.opacity(0.0, |p| {
                    let settled = Motion::SETTLED;
                    paint_bar_with(p, &bar, dark, accent, None, &settled, backdrop, behind);
                });
            });
            // Clipped to nothing: the backdrops and shadows are made, nothing is drawn. The
            // bar's, then with its format menu open.
            bar.menu.open = true;
            p.clip(nowhere, |p| {
                let settled = Motion::SETTLED;
                paint_bar_with(p, &bar, dark, accent, None, &settled, backdrop, behind);
            });
            p.finish()
        });
        if let Err(e) = prepared {
            warn!("editor: cannot prepare the colour picker's bar: {e}");
            return;
        }
        self.picker_ready = Some(key);
        debug!(
            us = started.elapsed().as_micros() as u64,
            acrylic = self.picker_scene.is_some(),
            "editor: colour picker's bar made ahead"
        );
    }

    /// The picker's bar for the window's size and the colour, format and toggle now.
    fn new_picker_bar(&self) -> Bar {
        let client = self.client_rect();
        editor_picker_bar(
            client,
            self.scale,
            self.picked,
            self.picker_format,
            self.picker_copy_on_click,
        )
    }

    /// Makes the picker's bar again (the colour, the format or the toggle changed, or the
    /// window), keeping its buttons' looks; its menu closes.
    pub(super) fn picker_bar_again(&mut self) {
        let fresh = self.new_picker_bar();
        let (color, format, on) = (self.picked, self.picker_format, self.picker_copy_on_click);
        if let Some(k) = &mut self.picker {
            k.bar = bar_again(&k.bar, fresh, color, format, on);
        }
        self.show_live();
    }

    /// With no colour picked, the bar shows the one under the pointer, live: the
    /// magnifier's middle pixel, as a click would pick it (in place, no new bar).
    pub(super) fn show_live(&mut self) {
        if self.picked[3] != 0 {
            return;
        }
        let Some((_, cells)) = &self.magnifier else {
            return;
        };
        let mid = MAGNIFIER_CELLS / 2;
        let Some(c) = cells.pixel(mid, mid).filter(|c| c[3] > 0) else {
            return;
        };
        if let Some(k) = &mut self.picker {
            show_colour(&mut k.bar, [c[0], c[1], c[2], 0xff]);
        }
    }

    pub(super) fn hide_magnifier(&mut self) {
        if let Some(old) = self.magnifier.take() {
            self.magnifier_fade.leave(old, self.frame_now());
        }
    }

    /// Picking ends: the tool `to`, no bar, no magnifier.
    pub(super) fn leave_picker(&mut self, to: Tool) {
        let e = self.markup.choose_tool(to);
        self.auto.note(e);
        self.picker_goes();
        self.hide_magnifier();
        self.copied.clear();
    }

    /// The picker is no longer the tool (another was chosen, the crop started): its bar
    /// goes.
    pub(super) fn sync_picker(&mut self) {
        if self.picker.is_some() && self.markup.tools.tool() != Tool::ColorPicker {
            self.picker_goes();
            self.hide_magnifier();
            self.copied.clear();
        }
    }

    /// The picker's bar goes, gone for input at once: it fades out and slides up over its
    /// acrylic, kept until it has ([`State::paint_now`]).
    fn picker_goes(&mut self) {
        if matches!(self.text_feedback, Some(CopyConfirmation::Colour { .. })) {
            self.text_feedback = None;
        }
        let Some(mut k) = self.picker.take() else {
            return;
        };
        let now = self.frame_now();
        k.motion.update(&k.bar, None, now);
        k.motion.leave(now);
        if k.motion.bar_ghost(now).is_some() {
            if let Some(area) = self.picker_ghost_area(&k.motion, now) {
                self.parts.push(area);
            }
            self.picker_leaving = Some(k.motion);
        } else {
            self.picker_scene = None;
        }
    }

    /// Where the picker's bar that went still paints at `now`, its shadow and slide with it.
    pub(super) fn picker_ghost_area(&self, motion: &BarAnimations, now: Instant) -> Option<Rect> {
        let (bar, _) = motion.bar_ghost(now)?;
        Some(bar.rect.grow(self.px(SHADOW_REACH_DIP)))
    }

    /// Virtual-key `vk` for the picker's bar, as the overlay's takes it ([`bar_key`]),
    /// while no flyout is open; false when it is not the bar's.
    pub(super) fn picker_key(&mut self, vk: u16, shift: bool, alt: bool) -> bool {
        if self.markup.flyout.is_some() {
            return false;
        }
        let Some(k) = &mut self.picker else {
            return false;
        };
        match bar_key(&mut k.bar, &mut k.focus, vk, shift, alt) {
            BarKey::NotMine => return false,
            BarKey::Used => {}
            BarKey::Activate(id) => self.picker_act(id),
            BarKey::Back => self.picker_act(ControlId::Back),
            BarKey::Pick => {
                if let Some(p) = self.pointer() {
                    self.pick(p);
                }
            }
        }
        true
    }

    /// Where the pointer is in the window, if it is over the picture.
    fn pointer(&self) -> Option<Point> {
        let p = client_cursor_pos(self.hwnd)?;
        (self.on_picture(p) && !self.over_controls(p)).then_some(p)
    }

    /// A button or menu item of the picker's bar acts. The overlay's meanings, as far as an
    /// editor allows: Back (and Esc) returns to the tool chosen before the picker, Close
    /// leaves picking for the Select tool (the editor stays open); the value copies the
    /// colour, the format menu sets how the bar shows it, the toggle turns "Copy on click"
    /// over in every window.
    pub(super) fn picker_act(&mut self, id: ControlId) {
        match id {
            ControlId::Back => {
                let back = self.picker.as_ref().map_or(Tool::Select, |k| k.back);
                self.leave_picker(back);
            }
            ControlId::Close => self.leave_picker(Tool::Select),
            ControlId::FormatHex | ControlId::FormatRgb => {
                if let Some(format) = ColorFormat::of(id) {
                    self.picker_format = format;
                    // As in the overlay: the format chosen is the one `last` copies.
                    self.picker_last_copied = format;
                }
                self.picker_bar_again();
            }
            ControlId::HexValue | ControlId::RgbValue => {
                // Copied by hand: "Copy on click" set to `last` copies in this format.
                self.picker_last_copied = self.picker_format;
                self.copy_colour(self.picker_format);
            }
            ControlId::CopyOnClick => {
                self.picker_copy_on_click = !self.picker_copy_on_click;
                self.picker_bar_again();
                self.requests
                    .push(EditorRequest::PickerCopyOnClick(self.picker_copy_on_click));
            }
            _ => {}
        }
    }

    /// A click (or Enter) at `p` on the picture while picking: the colour there shows on
    /// the bar; with "Copy on click" it also goes to the clipboard at once, and the bar
    /// confirms it in place, as on the overlay. A new colour not copied ends a check
    /// showing: the bar no longer shows what was copied.
    pub(super) fn pick(&mut self, p: Point) {
        let at = self.picture_at(p);
        let px = Point {
            x: at.x.floor() as i32,
            y: at.y.floor() as i32,
        };
        if !self.visible().contains(px) {
            return;
        }
        let (pixels, origin) = self.painted(px);
        let (x, y) = (
            at.x.floor() - origin.x as f32,
            at.y.floor() - origin.y as f32,
        );
        if x < 0.0 || y < 0.0 {
            return;
        }
        let Some(c) = pixels.pixel(x as u32, y as u32) else {
            return;
        };
        let colour = picker_colour(c);
        if colour != self.picked {
            self.copied.clear();
        }
        self.picked = colour;
        self.picker_bar_again();
        if self.picker_copy_on_click {
            self.copy_colour(copy_format(
                self.picker_copy_format,
                self.picker_last_copied,
            ));
        }
    }

    /// Copies the colour picked in `format` (the tests' stand-in, never the clipboard, in
    /// tests); the bar shows it, so it confirms it in place: the value's copy button shows
    /// the check, as on the overlay ([`State::confirm_copy`]).
    fn copy_colour(&mut self, format: ColorFormat) {
        if self.picked[3] == 0 {
            return;
        }
        let text = format.text(self.picked);
        self.ask_text_copy(
            &text,
            CopyConfirmation::Colour {
                button: self.picker_format.value_id(),
                colour: self.picked,
            },
        );
    }

    /// Copy button `id` copied what its bar shows: it confirms it with the check for 1.5 s
    /// instead of a toast ([`CopiedCheck`]); a new copy starts it again.
    pub(super) fn confirm_copy(&mut self, id: ControlId) {
        self.copied.copied(id, Instant::now());
        self.arm_check_timer();
    }

    /// Sets [`CHECK_TIMER`] for when the check showing goes back to Copy's glyph (the next
    /// schedule then paints it), or stops it with none.
    pub(super) fn arm_check_timer(&mut self) {
        let now = Instant::now();
        self.copied.expire(now);
        match self.copied.ends() {
            Some(end) => {
                let ms = u32::try_from(end.saturating_duration_since(now).as_millis())
                    .unwrap_or(u32::MAX)
                    .max(1);
                self.arm_timer(CHECK_TIMER, Duration::from_millis(u64::from(ms)));
            }
            None => {
                // SAFETY: our window and timer.
                let _ = unsafe { KillTimer(Some(self.hwnd), CHECK_TIMER) };
            }
        }
    }

    /// Whether `p` is on the command row, the open flyout, or the picker's bar or its open
    /// menu.
    pub(super) fn over_controls(&self, p: Point) -> bool {
        self.markup.over_controls(p) || self.picker.as_ref().is_some_and(|k| over_bar(&k.bar, p))
    }

    /// Cache a small native patch around the loupe. Its outer five cells
    /// provide room to move without a read-back. Never sample past the crop.
    pub(super) fn painted(&mut self, at: Point) -> (Arc<Bitmap>, Point) {
        let doc = &self.markup.doc;
        if !doc.paints_foreground() && doc.crop().is_none() {
            return (Arc::clone(&self.picture), Point::default());
        }
        let key = PaintedKey {
            revision: doc.revision(),
            crop: doc.crop(),
        };
        let crop = key.crop.unwrap_or_else(|| self.full());
        let around = |half: i32| {
            Rect {
                left: at.x - half,
                top: at.y - half,
                right: at.x + half + 1,
                bottom: at.y + half + 1,
            }
            .intersect(&crop)
        };
        if let Some((k, b, o)) = &self.painted
            && *k == key
        {
            let held = Rect {
                left: o.x,
                top: o.y,
                right: o.x + b.size.w as i32,
                bottom: o.y + b.size.h as i32,
            };
            if b.size.w == 0
                || around((snip_render::MAGNIFIER_CELLS / 2) as i32)
                    .is_some_and(|r| held.intersect(&r) == Some(r))
            {
                return (Arc::clone(b), *o);
            }
        }
        let Some(area) = around(63) else {
            return (Arc::new(Bitmap::new(Size::default())), Point::default());
        };
        let pixels = if doc.paints_foreground() {
            self.image.as_ref().and_then(|image| {
                snip_render::sample_picture(&self.renderer, image, doc, crop, area)
            })
        } else {
            self.picture.crop(area)
        };
        let origin = Point {
            x: area.left,
            y: area.top,
        };
        #[cfg(test)]
        let pixels = pixels.filter(|_| !self.fail_flatten);
        let b = Arc::new(pixels.unwrap_or_else(|| {
            self.show_toast(ToastKind::Problem, PICKING_FAILED.into());
            Bitmap::new(Size::default())
        }));
        self.painted = Some((key, Arc::clone(&b), origin));
        (b, origin)
    }

    /// Where the picker's bar and its menu paint, shadows included.
    pub(super) fn picker_area(&self) -> Option<Rect> {
        let k = self.picker.as_ref()?;
        let mut r = k.bar.rect;
        // The menu while open, and while it fades out once closed.
        if k.bar.menu_open() || k.motion.menu_closing(self.frame_now()) {
            r = r.union(&k.bar.menu.rect);
        }
        Some(r.grow(self.px(SHADOW_REACH_DIP)))
    }

    /// The area under the picker's bar and its menu (open or not) its acrylic reads, grown
    /// by the blur's reach, inside the window.
    pub(super) fn picker_scene_area(&self) -> Option<Rect> {
        self.picker_scene_area_of(&self.picker.as_ref()?.bar)
    }

    /// [`State::picker_scene_area`] of the picker's bar `bar`.
    fn picker_scene_area_of(&self, bar: &Bar) -> Option<Rect> {
        self.sample_area(bar.rect.union(&bar.menu.rect))
    }

    /// Paints what the window shows under the picker's bar and its menu off-screen, for
    /// their acrylic. None without acrylic or without the bar.
    pub(super) fn make_picker_scene(&mut self) {
        if self.picker.is_none() && self.picker_scene.is_some() {
            // A departing bar keeps its picture until the fade ends.
            return;
        }
        self.picker_scene = None;
        if !self.acrylic {
            return;
        }
        let area = self.picker_scene_area().or_else(|| {
            // A graphics reset can also fall during the exit animation.
            let (bar, _) = self.picker_leaving.as_ref()?.bar_ghost(self.frame_now())?;
            self.picker_scene_area_of(&bar)
        });
        let Some(area) = area else {
            return;
        };
        self.paint_picker_scene(area);
    }

    fn paint_picker_scene(&mut self, area: Rect) {
        if let Some(scene) = self.panel_scene(area, "colour picker's bar") {
            self.picker_scene = Some(scene);
        }
    }
}
