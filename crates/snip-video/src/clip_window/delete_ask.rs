//! Delete's question in the clip window, when the Recycle Bin cannot take the clip (turned
//! off for its drive, or the clip too big for it): "Delete this video permanently?", the
//! shared content dialog ([`CLIP_DELETE_FOR_GOOD`]) over the window, which its smoke
//! darkens. It opens and closes as WinUI's ContentDialog does (the `DIALOG` category); Delete is its
//! accent button and its default (Enter), Esc is Cancel, Tab and Shift+Tab move between
//! the buttons.
//!
//! The player stays let go while it shows. Delete removes the clip for good on a worker and
//! the window closes; Cancel opens the clip again where it was. A Delete said here holds for
//! the rest of the window's life (a later Delete in it does not ask again), never for
//! another window.

use super::*;

use snip_render::{CLIP_DELETE_FOR_GOOD, content_dialog, paint_content_dialog};

/// The question's state and its motion.
pub(super) struct DeleteAsk {
    /// The dialog's buttons, placed (while it opens, shows or closes).
    bar: Option<Bar>,
    shown: Presence,
    /// Its buttons' blends.
    anims: BarAnimations,
    backdrop: Backdrop,
    /// The button pressed and not let go yet.
    pressed: Option<ControlId>,
    /// Where the player was, to open it again: set while the question shows.
    resume: Option<Resume>,
    /// The user said Delete to it in this window.
    said_delete: bool,
    /// Its smoke moved at the last frame (one more whole frame after it settles).
    smoke_moved: bool,
    /// Its buttons moved at the last frame.
    moved: bool,
}

impl DeleteAsk {
    /// Windows' "Animation effects" turned `on` or off: turned off, the question is where
    /// it goes at once.
    pub(super) fn set_enabled(&mut self, on: bool) {
        self.shown.set_enabled(on);
        self.anims.set_enabled(on);
    }

    pub(super) fn new(animate: bool) -> DeleteAsk {
        DeleteAsk {
            bar: None,
            shown: Presence::new(DIALOG, animate),
            anims: BarAnimations::new(animate),
            backdrop: Backdrop::new(0.0),
            pressed: None,
            resume: None,
            said_delete: false,
            smoke_moved: false,
            moved: false,
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.bar.is_some()
    }

    /// Whether the question shows (not closing).
    pub(super) fn asking(&self) -> bool {
        self.resume.is_some() && self.shown.shown()
    }

    /// Whether the user has said Delete to the question in this window.
    pub(super) fn said_delete(&self) -> bool {
        self.said_delete
    }

    pub(super) fn new_backdrop(&mut self) {
        self.backdrop = Backdrop::new(0.0);
    }

    /// Whether it needs frames: moving, or one more after it moved.
    pub(super) fn moving(&self, now: Instant) -> bool {
        self.smoke_moved || self.moved || self.shown.running(now) || self.anims.running(now)
    }
}

impl State {
    /// The question opens: the bar's hover and tooltip go, and the volume flyout closes.
    pub(super) fn ask_delete_for_good(&mut self, resume: Resume, now: Instant) {
        info!("clip: asks before deleting for good");
        if self.flyout_open() {
            self.close_flyout(now);
        }
        self.rest_on(None, now);
        self.tip_presence.set(false, now);
        self.set_focus(None);
        let a = &mut self.delete_ask;
        a.resume = Some(resume);
        a.pressed = None;
        a.shown.set(true, now);
        a.backdrop = Backdrop::new(0.0);
        self.relayout_delete_ask();
        let mut anims = BarAnimations::new(self.animate);
        if let Some(d) = &self.delete_ask.bar {
            anims.bar_at_once(d);
            anims.update(d, None, now);
        }
        self.delete_ask.anims = anims;
        self.bar.hover(None);
        self.whole = true;
    }

    /// The answer: Delete (`for_good`) or Cancel. The dialog fades out over the window's
    /// next step.
    fn delete_ask_answer(&mut self, for_good: bool, now: Instant) {
        let Some(resume) = self.delete_ask.resume.take() else {
            return;
        };
        info!(for_good, "clip: answered the question");
        let a = &mut self.delete_ask;
        a.shown.set(false, now);
        a.pressed = None;
        a.said_delete |= for_good;
        if self.focus.is_some_and(is_ask_control) {
            self.focus = None;
        }
        self.bar.hover(self.pointer);
        self.whole = true;
        self.delete_answered(for_good, resume, now);
    }

    /// The dialog placed again, centred in the window (a new size or scale).
    pub(super) fn relayout_delete_ask(&mut self) {
        if !self.delete_ask.shown.shown() && self.delete_ask.bar.is_none() {
            return;
        }
        let mut d = content_dialog(self.client_rect(), self.scale, &CLIP_DELETE_FOR_GOOD);
        if self.delete_ask.asking() {
            d.hover(self.pointer);
        }
        self.delete_ask.bar = Some(d);
        if let Some(r) = self.delete_ask_area() {
            self.parts.push(r);
        }
    }

    /// The dialog's box and its shadow (for repaints while it is settled).
    fn delete_ask_area(&self) -> Option<Rect> {
        self.delete_ask
            .bar
            .as_ref()
            .map(|d| grow(d.rect, self.px(SHADOW_DIP)))
    }

    // ---------- Keys and the mouse ----------

    /// A key while the question shows: `Some(true)`, as it takes every key; `None` when it
    /// does not show. Esc is Cancel, Enter and Space press the focused button (Enter with
    /// none focused is Delete, the default), Tab and Shift+Tab move the focus.
    pub(super) fn delete_ask_key(
        &mut self,
        vk: u16,
        ctrl: bool,
        shift: bool,
        repeat: bool,
        now: Instant,
    ) -> Option<bool> {
        if !self.delete_ask.asking() {
            return None;
        }
        if vk == VK_TAB.0 && !ctrl {
            let next = self
                .delete_ask
                .bar
                .as_ref()
                .map(|b| b.next_focus(self.focus, shift));
            self.set_focus(next);
            if let Some(r) = self.delete_ask_area() {
                self.parts.push(r);
            }
            return Some(true);
        }
        // A held key answers once.
        if repeat {
            return Some(true);
        }
        if vk == VK_ESCAPE.0 {
            self.delete_ask_answer(false, now);
        } else if (vk == VK_RETURN.0 || vk == VK_SPACE.0) && !ctrl {
            match self.focus.filter(|f| is_ask_control(*f)) {
                Some(id) => self.delete_ask_answer(id == ControlId::DialogPrimary, now),
                None if vk == VK_RETURN.0 => self.delete_ask_answer(true, now),
                None => {}
            }
        }
        Some(true)
    }

    /// The pointer while the question shows: its buttons' hover; true when it shows (nothing
    /// under it takes the pointer).
    pub(super) fn delete_ask_mouse_move(&mut self, p: Point, now: Instant) -> bool {
        if !self.delete_ask.asking() {
            return false;
        }
        if let Some(d) = self.delete_ask.bar.as_mut()
            && d.hover(Some(p))
            && let Some(r) = self.delete_ask_area()
        {
            self.parts.push(r);
        }
        self.rest_on(None, now);
        true
    }

    /// The pointer left the window: no button of the question is hovered.
    pub(super) fn delete_ask_mouse_left(&mut self) {
        if let Some(d) = self.delete_ask.bar.as_mut()
            && d.hover(None)
            && let Some(r) = self.delete_ask_area()
        {
            self.parts.push(r);
        }
    }

    /// A press while the question shows; true when it shows. A press off its buttons does
    /// nothing (the dialog is modal: no light dismiss).
    pub(super) fn delete_ask_left_down(&mut self, p: Point) -> bool {
        if !self.delete_ask.asking() {
            return false;
        }
        let Some(bar) = self.delete_ask.bar.as_mut() else {
            return true;
        };
        if let Some(id) = bar.hit(p) {
            if let Some(c) = bar.controls.iter_mut().find(|c| c.id == id) {
                c.state = ControlState::Pressed;
            }
            self.delete_ask.pressed = Some(id);
            self.capture();
            if let Some(r) = self.delete_ask_area() {
                self.parts.push(r);
            }
        }
        true
    }

    /// The press let go; true when it was the question's. Let go on the button pressed, it
    /// answers.
    pub(super) fn delete_ask_left_up(&mut self, p: Point, now: Instant) -> bool {
        let Some(id) = self.delete_ask.pressed.take() else {
            return false;
        };
        // SAFETY: plain call; releasing a capture we may not hold does nothing.
        let _ = unsafe { ReleaseCapture() };
        let hit = self.delete_ask.bar.as_ref().and_then(|b| b.hit(p));
        if let Some(r) = self.delete_ask_area() {
            self.parts.push(r);
        }
        // Back from pressed to hovered (or not).
        self.relayout_delete_ask();
        if hit == Some(id) && self.delete_ask.asking() {
            self.delete_ask_answer(id == ControlId::DialogPrimary, now);
        }
        true
    }

    // ---------- Frames and painting ----------

    /// Feeds the dialog's buttons into their blend tracker.
    pub(super) fn delete_ask_update_anims(&mut self, now: Instant) {
        if let Some(d) = &self.delete_ask.bar {
            self.delete_ask.anims.update(d, None, now);
        }
    }

    /// The question's motion: the whole window repaints while its smoke fades (and once
    /// after), its box while only its buttons move; once faded out, it goes.
    pub(super) fn delete_ask_frame(&mut self, now: Instant) {
        let smoke = self.delete_ask.shown.running(now);
        let buttons = self.delete_ask.anims.running(now);
        if smoke || self.delete_ask.smoke_moved {
            self.whole = true;
        } else if (buttons || self.delete_ask.moved)
            && let Some(r) = self.delete_ask_area()
        {
            self.parts.push(r);
        }
        self.delete_ask.smoke_moved = smoke;
        self.delete_ask.moved = buttons;
        if !self.delete_ask.shown.shown() && !smoke {
            self.delete_ask.bar = None;
        }
    }

    pub(super) fn paint_delete_ask(&self, p: &mut Painter<'_>, look: &ClipLook<'_>, now: Instant) {
        let Some(bar) = self.delete_ask.bar.as_ref() else {
            return;
        };
        let mut m = self.delete_ask.anims.motion(now);
        set_flyout_motion(&mut m, &self.delete_ask.shown, now);
        if m.flyout_reveal.is_some_and(|r| r <= 0.0) {
            return;
        }
        let look = ClipLook {
            motion: &m,
            backdrop: &self.delete_ask.backdrop,
            ..*look
        };
        paint_content_dialog(p, bar, self.client_rect(), &CLIP_DELETE_FOR_GOOD, &look);
    }
}

/// Whether `id` is one of the question's buttons.
fn is_ask_control(id: ControlId) -> bool {
    matches!(id, ControlId::DialogPrimary | ControlId::DialogClose)
}
