//! Spotlight is an editor mode. Geometry and previews live here, edits in
//! the drawing, and the original bitmap remains the input to Scan text.
use super::*;
use crate::overlay_window::{Retained, SpotPicker};
use snip_draw::spotlight::{Light, Spotlight};

use snip_render::{SpotItem, SpotPanel};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_LEFT, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};
mod motion;
#[cfg(test)]
pub(super) mod tests;

#[derive(Clone, Copy)]
struct Drag {
    at: Point,
    light: Option<Light>,
    add: bool,
    area: Option<Rect>,
}

#[derive(Default)]
pub(super) struct Active {
    picker: SpotPicker,
    current: Option<Light>,
    drag: Option<Drag>,
    keyboard: Option<Point>,
    wheel: i32,
    pub(super) slider: bool,
    choices: Spotlight,
    motion: motion::Motion,
}

impl Active {
    fn hit(&mut self, parts: &Retained, at: Point, crop: Rect) -> Option<Light> {
        // A wheel choice can cross the default chain. Recheck it against
        // the expanded list at the same point, without taking another step.
        let held = self
            .current
            .and_then(|l| l.part)
            .filter(|(p, _)| *p == at)
            .map(|(_, z)| (z.rect, 0));
        let z = self.picker.pick(parts.as_ref()?, at, crop, held)?;
        Some(Light {
            rect: z.rect,
            part: Some((at, z)),
        })
    }

    fn level(&mut self, parts: &Retained, crop: Rect, light: Light, n: i32) -> Option<Light> {
        // A light saved before a pan or zoom can extend out of view. Leave
        // it intact until its whole part is available to the picker again.
        if light.rect.intersect(&crop) != Some(light.rect) {
            return None;
        }
        let (p, _) = light.part?;
        let z = self
            .picker
            .pick(parts.as_ref()?, p, crop, Some((light.rect, n)))?;
        (z.rect != light.rect).then_some(Light {
            rect: z.rect,
            part: Some((p, z)),
        })
    }

    fn panel(&mut self, parts: &Retained, crop: Rect) -> SpotPanel {
        let last = self.choices.lights.last().copied();
        let shown = self.current.or(last);
        let label = match shown {
            Some(Light {
                part: Some((_, z)), ..
            }) => z.name(),
            Some(_) => "Area",
            None if parts.is_some() => "Point at a part",
            None => "Drag an area",
        };
        let steps = [-1, 1].map(|n| last.is_some_and(|l| self.level(parts, crop, l, n).is_some()));
        SpotPanel {
            label,
            size: shown.map_or_else(Size::default, |l| l.rect.size()),
            count: self.choices.lights.len() as u8,
            parts: parts.is_some(),
            steps,
            dim: self.choices.dim,
            blur: self.choices.blur,
        }
    }

    fn drag(&mut self, at: Point) -> bool {
        let Some(d) = &mut self.drag else {
            return false;
        };
        let r = Rect {
            left: d.at.x.min(at.x),
            right: d.at.x.max(at.x),
            top: d.at.y.min(at.y),
            bottom: d.at.y.max(at.y),
        };
        if !r.is_empty() && (d.area.is_some() || d.light.is_none() || r.width().max(r.height()) > 3)
        {
            d.area = Some(r);
        }
        true
    }

    fn proposed(&self, d: Drag) -> Option<Spotlight> {
        let mut next = self.choices.clone();
        let free = next
            .lights
            .iter()
            .rev()
            .find(|l| l.part.is_none() && l.rect.contains(d.at))
            .copied();
        let picked = if let Some(rect) = d.area {
            Light { rect, part: None }
        } else if !d.add
            && free.is_some()
            && !next
                .lights
                .iter()
                .any(|l| Some(l.rect) == d.light.map(|z| z.rect))
        {
            free?
        } else {
            d.light?
        };
        next.toggle(picked, d.add);
        Some(next)
    }
}

impl State {
    pub(super) fn spotting(&self) -> bool {
        matches!(
            self.markup.flyout.as_ref().map(|f| f.kind),
            Some(FlyoutKind::Spotlight(_))
        )
    }

    /// Spotlight owns the picture while its panel is open, even when the
    /// requested tool is already selected underneath it.
    pub(super) fn leave_spot(&mut self) {
        if self.spotting() {
            self.spot_cancel();
            if self.markup.pressed() {
                self.end_press();
            }
            self.markup.close_flyout();
            self.flyout_focus = None;
            if self.row_focus == Some(ControlId::Spotlight) {
                self.row_focus = None;
            }
            self.markup.refresh_toolbar();
        }
    }

    fn spot_panel(&mut self) -> SpotPanel {
        // Prefer the monitor geometry saved at capture. Without retained
        // parts, resolve the source monitor only when Spotlight first opens.
        if self.spot.is_none()
            && let Some(scale) = self
                .captured_parts
                .as_ref()
                .and_then(|p| p.capture_scale())
                .or_else(|| {
                    work_area_for(self.capture_area?)
                        .ok()
                        .map(|(_, scale)| scale)
                })
        {
            self.markup.doc.set_capture_scale(scale);
        }
        let crop = self.spot_bounds();
        self.spot
            .get_or_insert_with(Default::default)
            .panel(&self.captured_parts, crop)
    }

    fn refresh_spot(&mut self) {
        if let Some(FlyoutKind::Spotlight(before)) = self.markup.flyout.as_ref().map(|f| f.kind) {
            let next = self.spot_panel();
            if before != next {
                self.markup
                    .open_flyout_of(FlyoutKind::Spotlight(next), &self.layout);
            }
        }
    }

    pub(super) fn toggle_spot(&mut self) {
        if self.spotting() {
            return self.leave_spot();
        }
        if self.picker.is_some() {
            self.leave_picker(Tool::Select);
        }
        self.markup.set_scan_text(false);
        let panel = self.spot_panel();
        self.toggle_flyout(FlyoutKind::Spotlight(panel));
        self.markup.refresh_toolbar();
    }

    fn spot_scale(&self) -> u32 {
        (self.scale as f32 / self.zoom.factor).round().max(1.) as u32
    }

    pub(super) fn stop_spot_motion(&mut self) {
        let now = self.frame_now();
        let scale = self.spot_scale();
        if let Some(s) = &mut self.spot {
            s.motion.point(s.current.map(|l| l.rect), scale, now, false);
        }
    }
    pub(super) fn spot_dirty(&mut self) {
        self.parts.push(self.canvas());
        self.under.push(self.canvas());
    }

    pub(super) fn spot_history(&mut self, direct: bool) {
        let now = self.frame_now();
        let scale = self.spot_scale();
        let active = self.spot.get_or_insert_with(Default::default);
        if let Some(next) = self.markup.doc.spotlight() {
            active.choices.clone_from(next);
        } else {
            active.choices.lights.clear();
        }
        active
            .motion
            .sync(&active.choices.lights, scale, now, self.animations, direct);
        self.refresh_spot();
        self.spot_dirty();
    }

    fn set_lights(&mut self, next: Spotlight, amend: bool, direct: bool) {
        let active = self.spot.get_or_insert_with(Default::default);
        if next.lights.is_empty() {
            active.choices = next.clone();
        }
        if self.markup.doc.set_spotlight(next, amend) {
            self.auto.note(Effect::Changed);
            self.markup.refresh_toolbar();
            self.spot_history(direct);
        } else {
            self.refresh_spot();
        }
    }

    pub(super) fn spot_value(&mut self, item: SpotItem, value: u8) {
        let Some(active) = &mut self.spot else {
            return;
        };
        let mut next = active.choices.clone();
        match item {
            SpotItem::Dim => next.dim = value.clamp(20, 90),
            SpotItem::Blur => next.blur = value.min(100),
            _ => return,
        }
        if active.choices != next {
            let amend = std::mem::replace(&mut active.slider, self.pressing);
            self.set_lights(next, amend, true);
        }
    }

    pub(super) fn spot_item(&mut self, item: SpotItem, p: Point) {
        let crop = self.spot_bounds();
        let Some(active) = &mut self.spot else {
            return;
        };
        let mut next = active.choices.clone();
        match item {
            SpotItem::Clear => next.lights.clear(),
            SpotItem::Smaller | SpotItem::Larger => {
                let Some(&last) = next.lights.last() else {
                    return;
                };
                let n = if item == SpotItem::Larger { 1 } else { -1 };
                let Some(light) = active.level(&self.captured_parts, crop, last, n) else {
                    return;
                };
                next.change_level(next.lights.len() - 1, light);
            }
            SpotItem::Dim | SpotItem::Blur => {
                if let Some(s) = self
                    .markup
                    .flyout
                    .as_ref()
                    .and_then(|f| f.slider_for(ControlId::SpotItem(item)))
                {
                    self.spot_value(item, s.value_at(p.x) as u8);
                }
                return;
            }
        }
        self.set_lights(next, false, false);
    }

    // Map the paint and hit-test clip back into source pixels. Only a
    // complete pixel may become part of a newly placed light.
    fn spot_bounds(&self) -> Rect {
        let area = self.picture_area();
        let view = self.view();
        let start = view.to_picture(PointF {
            x: area.left as f32,
            y: area.top as f32,
        });
        let end = view.to_picture(PointF {
            x: area.right as f32,
            y: area.bottom as f32,
        });
        let bounds = Rect {
            left: start.x.ceil() as i32,
            top: start.y.ceil() as i32,
            right: end.x.floor() as i32,
            bottom: end.y.floor() as i32,
        };
        bounds.intersect(&self.visible()).unwrap_or_default()
    }

    fn spot_at(&self, p: Point) -> Point {
        let at = self.picture_at(p);
        let r = self.spot_bounds();
        Point {
            x: (at.x.floor() as i32).clamp(r.left, r.right),
            y: (at.y.floor() as i32).clamp(r.top, r.bottom),
        }
    }

    // Panning or zooming can hide a draft's anchor while the pointer is
    // captured. Never turn that stale preview into an edit on release.
    pub(super) fn spot_view_changed(&mut self) {
        if !self.spotting() {
            return;
        }
        let bounds = self.spot_bounds();
        if self.spot.as_ref().is_some_and(|s| {
            s.keyboard.is_some_and(|at| !bounds.contains(at))
                || s.drag.is_some_and(|d| !bounds.contains(d.at))
                || s.current
                    .is_some_and(|l| l.rect.intersect(&bounds) != Some(l.rect))
        }) {
            self.spot_cancel();
        }
        self.refresh_spot();
    }

    fn point_spot(&mut self, pick: Option<Light>, direct: bool) {
        let now = self.frame_now();
        let scale = self.spot_scale();
        let Some(active) = &mut self.spot else {
            return;
        };
        if active.current == pick {
            return;
        }
        let old = std::mem::replace(&mut active.current, pick);
        if old.map(|l| l.rect) == pick.map(|l| l.rect) {
            return;
        }
        active
            .motion
            .point(pick.map(|l| l.rect), scale, now, self.animations && !direct);
        self.refresh_spot();
        self.spot_dirty();
    }

    pub(super) fn spot_down(&mut self, p: Point, shift: bool) -> bool {
        if !self.spotting() {
            return false;
        }
        if !self.on_picture(p) {
            self.leave_spot();
            return true;
        }
        if let Some(active) = &mut self.spot
            && active.keyboard.is_some()
        {
            if active.drag.is_some() {
                self.spot_cancel();
            } else {
                active.keyboard = None;
                self.spot_dirty();
            }
        }
        let at = self.spot_at(p);
        self.begin_light(at, shift);
        self.press();
        true
    }

    fn begin_light(&mut self, at: Point, add: bool) {
        let crop = self.spot_bounds();
        let Some(active) = &mut self.spot else {
            return;
        };
        let light = active.hit(&self.captured_parts, at, crop);
        active.drag = Some(Drag {
            at,
            light,
            add,
            area: None,
        });
        self.point_spot(light, false);
    }

    pub(super) fn dragging_light(&self) -> bool {
        self.spot.as_ref().is_some_and(|s| s.drag.is_some())
    }

    // A keyboard placement can coexist with a press on a toolbar button.
    // Only the pointer that started a light owns capture and its release.
    pub(super) fn mouse_light(&self) -> bool {
        self.spot
            .as_ref()
            .is_some_and(|s| s.drag.is_some() && s.keyboard.is_none())
    }

    fn move_light(&mut self, at: Point) {
        let now = self.frame_now();
        let scale = self.spot_scale();
        let crop = self.spot_bounds();
        let Some(active) = &mut self.spot else {
            return;
        };
        if active.drag(at) {
            if let Some(d) = active.drag
                && let Some(rect) = d.area
                && let Some(next) = active.proposed(d)
            {
                active
                    .motion
                    .sync(&next.lights, scale, now, self.animations, true);
                self.point_spot(Some(Light { rect, part: None }), true);
            }
        } else {
            let light = active.hit(&self.captured_parts, at, crop);
            self.point_spot(light, false);
        }
    }

    pub(super) fn spot_move(&mut self, p: Option<Point>) {
        let Some(active) = &mut self.spot else {
            return;
        };
        if active.keyboard.is_some() && active.drag.is_some() {
            return;
        }
        if active.keyboard.take().is_some() {
            self.spot_dirty();
        }
        if let Some(p) = p
            && self.spotting()
            && (self.dragging_light() || (self.on_picture(p) && !self.markup.over_controls(p)))
        {
            self.move_light(self.spot_at(p));
        } else if !self.dragging_light() {
            self.point_spot(None, false);
        }
    }

    pub(super) fn end_light(&mut self, at: Option<Point>, add: bool, commit: bool) {
        // Only a live panel may turn a preview into a document edit.
        let commit = commit && self.spotting();
        let Some(active) = &mut self.spot else {
            return;
        };
        if let Some(at) = at {
            active.drag(at);
        }
        let Some(mut drag) = active.drag.take() else {
            return;
        };
        drag.add |= add;
        let release = active.keyboard.is_none() && self.pressing;
        let next = if commit { active.proposed(drag) } else { None };
        self.point_spot(None, drag.area.is_some());
        if let Some(next) = next {
            self.set_lights(next, false, drag.area.is_some());
        } else if drag.area.is_some() {
            self.spot_history(true);
        }
        if release {
            self.release();
        }
    }

    pub(super) fn spot_up(&mut self, p: Point, add: bool) {
        self.end_light(Some(self.spot_at(p)), add, true);
    }

    pub(super) fn spot_wheel(&mut self, p: Point, delta: i32) -> bool {
        if !self.spotting()
            || self.dragging_light()
            || !self.on_picture(p)
            || self.markup.over_controls(p)
        {
            return false;
        }
        let at = self.spot_at(p);
        let Some(active) = &mut self.spot else {
            return false;
        };
        if (delta > 0) != (active.wheel > 0) {
            active.wheel = 0;
        }
        let n = notches(&mut active.wheel, delta);
        if n != 0 {
            self.step_light(at, n);
        }
        true
    }

    fn step_light(&mut self, at: Point, n: i32) {
        let crop = self.spot_bounds();
        let Some(active) = &mut self.spot else {
            return;
        };
        let Some(raw) = active.hit(&self.captured_parts, at, crop) else {
            return;
        };
        let mut next = active.choices.clone();
        let index = next
            .lights
            .iter()
            .rposition(|l| l.part.is_some() && active.picker.contains(l.rect));
        let base = index.map_or(raw, |i| Light {
            rect: next.lights[i].rect,
            ..raw
        });
        if let Some(picked) = active.level(&self.captured_parts, crop, base, n) {
            if active.keyboard.is_some() {
                active.keyboard = Some(at);
            }
            self.point_spot(Some(picked), false);
            if let Some(i) = index {
                next.change_level(i, picked);
                self.set_lights(next, false, false);
            }
        }
    }

    pub(super) fn spot_cancel(&mut self) {
        if self.spot.is_none() {
            return;
        }
        self.end_light(None, false, false);
        self.point_spot(None, false);
        if let Some(active) = &mut self.spot {
            active.slider = false;
            active.wheel = 0;
            if active.keyboard.take().is_some() {
                self.spot_dirty();
            }
        }
    }

    pub(super) fn spot_running(&self, now: Instant) -> bool {
        self.spot.as_ref().is_some_and(|s| s.motion.running(now))
    }

    pub(super) fn spot_keys(&mut self, vk: u16, mods: ArrowMods, repeat: bool) -> bool {
        if !self.spotting() || mods.alt || self.pressing {
            return false;
        }
        let crop = self.spot_bounds();
        if crop.is_empty() {
            return false;
        }
        let Some(active) = &mut self.spot else {
            return false;
        };
        let step = if mods.ctrl { 10 } else { 1 };
        let mut at = active.keyboard.unwrap_or(Point {
            x: (crop.left + crop.right) / 2,
            y: (crop.top + crop.bottom) / 2,
        });
        if vk == VK_TAB.0 {
            if active.keyboard.is_some() {
                self.spot_cancel();
                self.flyout_focus = None;
                return false;
            }
            let edge = self.markup.flyout.as_ref().and_then(|f| {
                let mut enabled = f
                    .controls
                    .iter()
                    .filter(|c| c.state != ControlState::Disabled);
                if mods.shift {
                    enabled.next()
                } else {
                    enabled.next_back()
                }
            });
            if self.flyout_focus.is_none() || edge.map(|c| c.id) != self.flyout_focus {
                return false;
            }
            self.flyout_focus = None;
        } else if active.keyboard.is_none() {
            return false;
        } else if vk == VK_LEFT.0 {
            at.x -= step;
        } else if vk == VK_RIGHT.0 {
            at.x += step;
        } else if vk == VK_UP.0 {
            at.y -= step;
        } else if vk == VK_DOWN.0 {
            at.y += step;
        } else if vk == VK_SPACE.0 || vk == VK_RETURN.0 {
            if repeat {
                return true;
            }
            if self.dragging_light() {
                self.end_light(Some(at), mods.shift, true);
            } else {
                self.begin_light(at, mods.shift);
                if vk == VK_RETURN.0 {
                    self.end_light(Some(at), mods.shift, true);
                }
            }
            return true;
        } else {
            return false;
        }
        at.x = at.x.clamp(crop.left, crop.right - 1);
        at.y = at.y.clamp(crop.top, crop.bottom - 1);
        active.keyboard = Some(at);
        self.move_light(at);
        self.spot_dirty();
        true
    }
}

impl State {
    pub(super) fn panel_value(&mut self, id: ControlId, value: u8) {
        match id {
            ControlId::FrameItem(snip_render::FrameItem::Slider(key)) => {
                self.frame_value(key, value)
            }
            ControlId::SpotItem(key) => self.spot_value(key, value),
            _ => {}
        }
    }

    pub(super) fn spot_layer(
        &self,
        p: &mut Painter<'_>,
        part: Rect,
        shown: RectF,
        now: Instant,
    ) -> bool {
        let Some(image) = &self.image else {
            return false;
        };
        let active = self.spot.as_ref().filter(|a| a.motion.veil(now) > 0.);
        let doc = &self.markup.doc;
        let draft = self.markup.tools.in_progress();
        let hidden = self.markup.tools.hidden();
        if active.is_none()
            && part == self.full()
            && !matches!(draft, Some(snip_draw::Object::Redaction(_)))
            && !doc
                .objects()
                .any(|(id, o)| Some(id) != hidden && matches!(o, snip_draw::Object::Redaction(_)))
        {
            self.picture_layer.borrow_mut().take();
            return false;
        }
        let (dim, blur) = active.map_or((0, 0), |a| (a.choices.dim, a.choices.blur));
        self.picture_layer
            .borrow_mut()
            .get_or_insert_with(Default::default)
            .prepare_preview(
                p,
                image,
                doc,
                part,
                (shown, self.canvas()),
                dim,
                blur,
                draft,
                hidden,
            );
        true
    }

    pub(super) fn draw_spot(
        &self,
        p: &mut Painter<'_>,
        image: &snip_render::Image,
        part: Rect,
        shown: RectF,
        now: Instant,
    ) {
        let layer = self.picture_layer.borrow();
        let Some(layer) = layer.as_deref() else {
            return;
        };
        if let Some(active) = self.spot.as_ref().filter(|a| a.motion.veil(now) > 0.) {
            active.motion.draw(p, layer, image, part, shown, now);
        } else {
            layer.paint(p, image, part, shown, &[], 1.);
        }
    }

    pub(super) fn spot_outline(&self, p: &mut Painter<'_>, now: Instant) {
        let Some(active) = &self.spot else {
            return;
        };
        let view = self.view();
        active
            .motion
            .outline(p, view, self.scale, self.markup.doc.light_radius(), now);
        if let Some(at) = active.keyboard {
            let at = view.point(PointF {
                x: at.x as f32,
                y: at.y as f32,
            });
            let a = self.px(6.) as f32;
            for (width, colour) in [(3., [0, 0, 0, 255]), (1., [255; 4])] {
                p.line(
                    PointF { x: at.x - a, ..at },
                    PointF { x: at.x + a, ..at },
                    width,
                    colour,
                );
                p.line(
                    PointF { y: at.y - a, ..at },
                    PointF { y: at.y + a, ..at },
                    width,
                    colour,
                );
            }
        }
    }
}
