//! The colour picker on the overlay.

use std::time::Instant;

use snip_geometry::{Mode, Point, Rect, Selection, dip_to_px};
use snip_render::{ToastColour, color_picker_bar_for, open_curve};

use super::misclick::over_capture_bar;
use super::{
    Cancel, HANDLE_REACH_DIP, Mods, OverlayResult, PICKER_DIM_TIME, PickerDim, SessionMode, Stage,
    State, Tip, cursor_pos, release_looks, session_dim_opacity,
};
use crate::picker::{BarKey, Picker, bar_again, bar_key, copy_format, show_colour};

/// With no colour fixed, the bar of `s` shows the picker's live colour, the one under the
/// pointer (in place: no new bar). True when it changed. Not for Narrator: only a fixed
/// colour is the bar's value.
pub(super) fn show_live(s: &mut super::Session) -> bool {
    match s.picker().and_then(Picker::live) {
        Some(c) => show_colour(&mut s.bar, c),
        None => false,
    }
}

impl State {
    /// Opens the colour picker: its bar replaces the capture bar (kept for Back),
    /// the dim fades out so the colours are true, the selection, its toolbar and the drawing
    /// wait unseen, and the desktop's pixels are read back for the magnifier.
    pub(super) fn open_picker(&mut self) {
        let now = Instant::now();
        let (from, animations, entering) = {
            let Some(s) = &mut self.session else { return };
            let &SessionMode::Snip {
                quick_markup,
                unified_overlay,
            } = &s.mode
            else {
                return;
            };
            let Some(frozen) = s.frozen.as_ref() else {
                return;
            };
            let from = session_dim_opacity(s, now);
            let animations = s.animations;
            let entering = !matches!(s.stage, Stage::Settled);
            if entering {
                s.stage = Stage::Settled;
                s.pacing = None;
                crate::turn_watch::stop();
            }
            s.picker_dim = if animations && from > 0.0 {
                Some(PickerDim {
                    from,
                    to: 0.0,
                    since: now,
                })
            } else {
                None
            };
            s.markup.close_flyout();
            s.magnetic.end_drag();
            let mut capture_bar = s.bar.clone();
            release_looks(&mut capture_bar);
            capture_bar.hover(None);
            let reach = dip_to_px(HANDLE_REACH_DIP, s.bar.scale_percent);
            let blank = Selection::new(Mode::Rectangle, self.layout.clone(), Vec::new(), reach);
            s.mode = SessionMode::Picker {
                picker: Box::new(Picker::new(
                    frozen,
                    &self.layout,
                    capture_bar,
                    blank,
                    self.picker_format,
                )),
                quick_markup,
                unified_overlay,
            };
            s.focus = None;
            s.tip = Tip::default();
            (from, animations, entering)
        };
        if entering {
            self.stop_fade_timer();
            for w in &mut self.windows {
                w.fade = None;
            }
        }
        let mut dim_failed = false;
        if animations && from > 0.0 {
            let curve = open_curve(PICKER_DIM_TIME.as_secs_f64()).lerp(from, 0.0);
            for w in &mut self.windows {
                dim_failed |= w.stack.fade_dim(&curve).is_err();
                w.commit_pending = true;
            }
        } else {
            for w in &mut self.windows {
                dim_failed |= w.stack.set_dim(0.0).is_err();
                w.commit_pending = true;
            }
        }
        if dim_failed {
            self.cancel_by(Cancel::Broken("the colour picker's dim failed"));
            return;
        }
        self.arm_tip(None);
        self.picker_bar();
        // The pointer may rest where the menu item was: the magnifier shows at once.
        if let Some(p) = (self.pointer_now)() {
            self.picker_move(p);
        }
        self.redraw();
    }

    /// The overlay opens by the colour picker's key ([`super::Overlay::show_picker`]): the
    /// session just made turns into the picker before its first frame, with no Back
    /// ([`Picker::by_key`]). The capture bar made for the monitor under the pointer stays
    /// unseen and places the picker's bar there; the magnifier shows at `pointer`.
    pub(super) fn open_picker_by_key(&mut self, pointer: Option<Point>) {
        let at = {
            let Some(s) = &mut self.session else { return };
            let &SessionMode::Snip {
                quick_markup,
                unified_overlay,
            } = &s.mode
            else {
                return;
            };
            let at = pointer.filter(|p| !over_capture_bar(s, *p));
            let Some(frozen) = s.frozen.as_ref() else {
                return;
            };
            let reach = dip_to_px(HANDLE_REACH_DIP, s.bar.scale_percent);
            let blank = Selection::new(Mode::Rectangle, self.layout.clone(), Vec::new(), reach);
            let picker = Picker::by_key(
                frozen,
                &self.layout,
                s.bar.clone(),
                blank,
                self.picker_format,
                at,
                s.animations,
                s.frame_period,
            );
            s.mode = SessionMode::Picker {
                picker: Box::new(picker),
                quick_markup,
                unified_overlay,
            };
            s.stage = Stage::Settled;
            s.picker_dim = None;
            at
        };
        let Some(s) = &mut self.session else { return };
        // With animations on, `around` is deferred until right after Frame 1 presents so
        // `setup_ms` never pays for the first staging readback; `follow` runs when `poll`
        // receives those pixels (or on the first pointer move).
        if !s.animations {
            if let Some((picker, frozen)) = s.picker_and_frozen() {
                picker.follow(at, &self.layout, frozen);
            }
            show_live(s);
        }
    }

    /// Starts the deferred 11 × 11 readback for an animated key-opened picker once Frame 1
    /// has been presented, off `setup_ms` / `first_frame_ms`.
    pub(super) fn start_picker_around(&mut self) {
        if let Some(s) = self.session.as_mut()
            && s.picker_by_key()
            && let (SessionMode::Picker { picker, .. }, Some(frozen)) =
                (&mut s.mode, s.frozen.as_ref())
        {
            picker.start_initial_around(frozen, &self.layout);
        }
    }

    /// Back, or Esc: the capture bar returns as it was, with the selection, its toolbar
    /// and the drawing, and the dim fades back in.
    pub(super) fn close_picker(&mut self) {
        let now = Instant::now();
        let (from, animations) = {
            let Some(s) = &mut self.session else { return };
            if !s.is_picker() {
                return;
            }
            let from = session_dim_opacity(s, now);
            let (picker, quick_markup, unified_overlay) = match std::mem::replace(
                &mut s.mode,
                SessionMode::Snip {
                    quick_markup: false,
                    unified_overlay: false,
                },
            ) {
                SessionMode::Picker {
                    picker,
                    quick_markup,
                    unified_overlay,
                } => (picker, quick_markup, unified_overlay),
                other => {
                    s.mode = other;
                    return;
                }
            };
            s.mode = SessionMode::Snip {
                quick_markup,
                unified_overlay,
            };
            let animations = s.animations;
            self.picker_format = picker.format;
            s.bar = picker.capture_bar;
            s.copied.clear();
            s.focus = None;
            s.tip = Tip::default();
            s.picker_dim = if animations && from < 1.0 {
                Some(PickerDim {
                    from,
                    to: 1.0,
                    since: now,
                })
            } else {
                None
            };
            (from, animations)
        };
        let mut dim_failed = false;
        if animations && from < 1.0 {
            let curve = open_curve(PICKER_DIM_TIME.as_secs_f64()).lerp(from, 1.0);
            for w in &mut self.windows {
                dim_failed |= w.stack.fade_dim(&curve).is_err();
                w.commit_pending = true;
            }
        } else {
            for w in &mut self.windows {
                dim_failed |= w.stack.set_dim(1.0).is_err();
                w.commit_pending = true;
            }
        }
        if dim_failed {
            self.cancel_by(Cancel::Broken("the colour picker's dim failed"));
            return;
        }
        self.arm_tip(None);
        let pointer = (self.pointer_now)();
        if let Some(s) = &mut self.session {
            s.bar.hover(pointer);
            s.markup.hover(pointer);
        }
        self.redraw();
    }

    /// Makes the picker's bar again for its colour and format, where the capture bar is,
    /// keeping its buttons' looks; with no colour fixed, it shows the live one.
    pub(super) fn picker_bar(&mut self) {
        let Some(s) = &mut self.session else { return };
        let Some(p) = s.picker() else { return };
        let centre = Point {
            x: (p.capture_bar.rect.left + p.capture_bar.rect.right) / 2,
            y: (p.capture_bar.rect.top + p.capture_bar.rect.bottom) / 2,
        };
        let monitor = self.layout.nearest(centre).clone();
        let on = self.picker_copy_on_click;
        let (color, format, can_return) = (p.color, p.format, p.can_return);
        let fresh = color_picker_bar_for(&monitor, color, format, on, can_return);
        s.bar = bar_again(&s.bar, fresh, color, format, on);
        show_live(s);
    }

    /// The pointer moved to `p` while the colour picker is open: the bar's hover and
    /// tooltip follow it, and on the screen the magnifier, and with no colour fixed the
    /// bar's live value. Repaints only when something shows differently: a move on the
    /// screen repaints the magnifier where it was and where it is, and the bar only when
    /// the colour under the pointer changed.
    pub(super) fn picker_move(&mut self, p: Point) {
        let Some(s) = &mut self.session else { return };
        let mut changed = s.bar.hover(Some(p));
        let pressed = s.press.is_some();
        let on_bar = over_capture_bar(s, p);
        changed |= match s.picker_and_frozen() {
            Some((picker, frozen)) => picker.follow((!on_bar).then_some(p), &self.layout, frozen),
            None => return,
        };
        changed |= show_live(s);
        if !pressed {
            changed |= self.track_tip(Some(p));
        }
        if changed {
            self.redraw();
        }
    }

    /// A click (or Enter) at `p` while the colour picker is open, Shift held or not
    /// (`shift`): the colour there is fixed on the bar. With "Copy on click" it also goes
    /// to the clipboard at once. In the picker opened by its key a click without Shift
    /// then closes the overlay, and the "Colour copied" toast shows the colour on the
    /// monitor clicked. Otherwise the bar confirms it in place: the value's copy button
    /// shows the check for 1.5 s ([`snip_render::CopiedCheck`]); the picker stays open. A
    /// new colour not copied ends a check showing: the bar no longer shows what was copied.
    ///
    /// Before the pointer-free picture is in, the colour is read from it once it is: the
    /// first picture may hold the pointer, drawn right where it clicks.
    pub(super) fn pick_at(&mut self, p: Point, shift: bool) {
        let pending = self
            .session
            .as_ref()
            .and_then(|s| s.frozen.as_ref())
            .is_some_and(|f| f.clean_pending());
        if pending {
            self.settle_clean();
        }
        let now = Instant::now();
        let Some(s) = &mut self.session else { return };
        let by_key = s.picker_by_key();
        let Some((picker, frozen)) = s.picker_and_frozen() else {
            return;
        };
        let Some(changed) = picker.fix(p, frozen, &self.layout) else {
            return;
        };
        let colour = picker.color;
        let value = picker.format.value_id();
        let format = copy_format(self.picker_copy_format, self.picker_last_copied);
        if by_key && !shift && self.picker_copy_on_click && colour[3] > 0 {
            let colour = ToastColour {
                color: colour,
                format,
            };
            let at = Rect {
                left: p.x,
                top: p.y,
                right: p.x + 1,
                bottom: p.y + 1,
            };
            if let Some(token) = self.guard_commit_result() {
                self.finish_result(OverlayResult::ColorCopied { colour, at }, token);
            }
            return;
        }
        let copy = (self.picker_copy_on_click && colour[3] > 0).then(|| format.text(colour));
        let copied = copy.is_some_and(|text| (self.copy_text)(&text));
        if copied {
            s.copied.copied(value, now);
        } else if changed {
            s.copied.clear();
        }
        if changed {
            self.picker_bar();
        }
        if copied {
            self.arm_extract_timer(now);
        }
        self.redraw();
    }

    /// A key while the colour picker is open, as its bar takes it in every window
    /// ([`bar_key`]): Esc closes its menu, else goes Back (opened by its own key, with no
    /// capture bar to go back to, it closes the overlay); Enter picks the colour under the
    /// pointer unless a button has the focus; the arrows move in the open menu; Tab moves
    /// the focus. Other keys are not the picker's.
    pub(super) fn picker_key(&mut self, vk: u16, mods: Mods) -> bool {
        let Some(s) = &mut self.session else {
            return false;
        };
        match bar_key(&mut s.bar, &mut s.focus, vk, mods.shift, mods.alt) {
            BarKey::NotMine => return false,
            BarKey::Used => self.redraw(),
            BarKey::Activate(id) => self.activate(id),
            BarKey::Back if !s.picker_by_key() => self.close_picker(),
            BarKey::Back => {
                let hook = self.key_from_hook;
                self.cancel_by(Cancel::Escape { hook });
            }
            BarKey::Pick => {
                if let Some(p) = (self.pointer_now)().or_else(cursor_pos) {
                    self.pick_at(p, mods.shift);
                }
            }
        }
        true
    }
}
