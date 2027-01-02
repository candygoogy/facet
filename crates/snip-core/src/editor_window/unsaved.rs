//! The unsaved-changes question ("Do you want to save your work?" with Save, Don't save and
//! Cancel): a Fluent content dialog painted in the window's own swap chain over a smoke
//! layer, with WinUI's ContentDialog motion ([`snip_render::DIALOG`]). It is a state of the window,
//! not a modal call: the window keeps painting while it asks, and the question takes the
//! mouse and the keys until it is answered. Esc is Cancel and Enter is Save (or the
//! focused button). Only when the swap chain is lost does Windows' task dialog ask instead.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use snip_geometry::{Point, Rect};
use snip_render::{
    Bar, ClipLook, ControlId, ControlState, DialogContent, Motion, Painter, content_dialog,
    paint_content_dialog,
};
use snip_win::message_data::client_point;
use snip_win::{CloseChoice, DISCARD_LABEL, SAVE_LABEL, UNSAVED_TEXT, UNSAVED_TITLE};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    HTCLIENT, IDC_ARROW, LoadCursorW, SetCursor, WM_CLOSE, WM_CONTEXTMENU, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SYSKEYDOWN,
};

use super::{SHADOW_REACH_DIP, Saving, State, note_kept};
use crate::uia::{Act, Group, Key};
use crate::win_input::key_down;

/// The question, in Snipping Tool's words; Save is the accent button.
pub(super) const UNSAVED: DialogContent = DialogContent {
    title: UNSAVED_TITLE,
    message: UNSAVED_TEXT,
    lines: 1,
    buttons: &[
        (ControlId::DialogPrimary, SAVE_LABEL),
        (ControlId::DialogSecondary, DISCARD_LABEL),
        (ControlId::DialogClose, snip_win::CANCEL_LABEL),
    ],
};

/// The question while it asks.
pub(super) struct Question {
    /// Its buttons, placed.
    pub(super) bar: Bar,
    /// Its own name for screen readers.
    pub(super) group: Group,
    /// The button with the keyboard focus (Tab).
    pub(super) focus: Option<ControlId>,
    /// The button the mouse went down on: it answers on release over it.
    pressed: Option<ControlId>,
}

/// What a button of the question answers.
fn choice_of(id: ControlId) -> CloseChoice {
    match id {
        ControlId::DialogPrimary => CloseChoice::Save,
        ControlId::DialogSecondary => CloseChoice::Discard,
        _ => CloseChoice::Cancel,
    }
}

#[cfg(test)]
impl super::Editor {
    /// Answers the unsaved question.
    pub(crate) fn answer_question_for_tests(&self, choice: CloseChoice) {
        assert!(self.asking());
        self.state.borrow_mut().answer(choice);
    }
}

impl State {
    /// Whether the question can be painted in the window: its swap chain is there and on
    /// a live device (made again first after a graphics reset).
    pub(super) fn can_ask_in_window(&mut self) -> bool {
        if self.target.is_some() && self.needs_recovery() {
            self.recover();
        }
        self.target.is_some() && !self.needs_recovery()
    }

    /// Asks the question in the window: it opens over everything, with nothing focused.
    pub(super) fn ask_unsaved(&mut self) {
        self.hide_tooltip();
        self.markup.close_flyout();
        self.markup.hover(None);
        self.row_focus = None;
        self.flyout_focus = None;
        static ASKED: AtomicU32 = AtomicU32::new(0);
        self.question = Some(Question {
            bar: content_dialog(self.client_rect(), self.scale, &UNSAVED),
            group: Group::Question(ASKED.fetch_add(1, Ordering::Relaxed)),
            focus: None,
            pressed: None,
        });
        self.question_backdrop = snip_render::Backdrop::new(0.0);
        self.question_looks = snip_render::BarLooks::new(self.animations);
        self.whole = true;
    }

    /// Whether the question asks.
    pub(super) fn asking(&self) -> bool {
        self.question.is_some()
    }

    /// The question answered with `choice`: it fades out, then the window closes, saves
    /// first, or stays.
    fn answer(&mut self, choice: CloseChoice) {
        if self.question.take().is_some_and(|q| q.pressed.is_some()) {
            self.release();
        }
        self.whole = true;
        match choice {
            CloseChoice::Cancel => note_kept(|k| k.cancelled = true),
            CloseChoice::Discard => {
                self.discard_capture();
                self.close_now();
            }
            CloseChoice::Save => {
                if self.save_destination(Saving::Wait).is_none() {
                    // Save as's own dialog opens next: the question goes at once, so the
                    // frame under that dialog no longer shows it.
                    self.question_motion =
                        snip_render::Appearing::new(snip_render::DIALOG, self.animations, same);
                    self.paint_logged(false);
                }
                if self.save_over_file(Saving::Wait) {
                    self.close_now();
                } else {
                    note_kept(|k| k.cancelled = true);
                }
            }
        }
    }

    /// The question placed again: a new size or scale.
    pub(super) fn place_question(&mut self) {
        let (client, scale) = (self.client_rect(), self.scale);
        if let Some(q) = &mut self.question {
            q.bar = content_dialog(client, scale, &UNSAVED);
            self.whole = true;
        }
    }

    /// The question's box and its shadow.
    fn question_area(&self) -> Option<Rect> {
        let q = self.question.as_ref()?;
        Some(q.bar.rect.grow(self.px(SHADOW_REACH_DIP)))
    }

    /// A message while the question asks: it takes the mouse and the keys (it is modal).
    /// `Some(result)` when it handled `msg`; `None` for the rest, which the window handles
    /// as ever.
    pub(super) fn question_message(
        &mut self,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> Option<Option<LRESULT>> {
        self.question.as_ref()?;
        let taken = Some(Some(LRESULT(0)));
        match msg {
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                // SAFETY: a system cursor.
                unsafe { SetCursor(LoadCursorW(None, IDC_ARROW).ok()) };
                Some(Some(LRESULT(1)))
            }
            WM_MOUSEMOVE => {
                self.question_hover(Some(client_point(lp)));
                taken
            }
            WM_MOUSELEAVE => {
                self.question_hover(None);
                // The window's own handling follows (it notes the leave).
                None
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                self.question_down(client_point(lp));
                taken
            }
            WM_LBUTTONUP => {
                self.question_up(client_point(lp));
                taken
            }
            WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL | WM_CONTEXTMENU => taken,
            WM_KEYDOWN => {
                let repeat = lp.0 & (1 << 30) != 0;
                self.question_key((wp.0 & 0xffff) as u16, repeat);
                taken
            }
            // Alt+F4 and the system menu as ever; the close they ask for waits for the
            // answer.
            WM_SYSKEYDOWN => Some(None),
            WM_CLOSE => taken,
            _ => None,
        }
    }

    pub(super) fn question_act(&mut self, key: Option<Key>, act: Option<Act>) {
        let Some(q) = &mut self.question else {
            return;
        };
        q.focus = match (key, act) {
            (Some(Key::Control(group, id)), Some(Act::Press)) if group == q.group => {
                return self.answer(choice_of(id));
            }
            (Some(Key::Control(group, id)), Some(Act::Focus)) if group == q.group => Some(id),
            (Some(Key::Bar(group)), Some(Act::Focus)) if group == q.group => None,
            _ => return,
        };
        self.push_question_area();
    }

    fn question_hover(&mut self, p: Option<Point>) {
        let Some(q) = &mut self.question else {
            return;
        };
        if q.pressed.is_none() && q.bar.hover(p) {
            self.push_question_area();
        }
    }

    fn question_down(&mut self, p: Point) {
        let Some(q) = &mut self.question else {
            return;
        };
        q.focus = None;
        let Some(id) = q.bar.hit(p) else {
            return;
        };
        q.pressed = Some(id);
        if let Some(c) = q.bar.controls.iter_mut().find(|c| c.id == id) {
            c.state = ControlState::Pressed;
        }
        self.press();
        self.push_question_area();
    }

    fn question_up(&mut self, p: Point) {
        let Some(q) = &mut self.question else {
            return;
        };
        let Some(id) = q.pressed.take() else {
            return;
        };
        let hit = q.bar.hit(p);
        self.release();
        self.place_question();
        if let Some(q) = &mut self.question {
            q.bar.hover(Some(p));
        }
        if hit == Some(id) {
            self.answer(choice_of(id));
        }
    }

    /// Esc is Cancel; Enter answers with the focused button, else Save; Space presses the
    /// focused button; Tab and Shift+Tab walk the buttons. Every other key waits.
    fn question_key(&mut self, vk: u16, repeat: bool) {
        let Some(q) = &mut self.question else {
            return;
        };
        if vk == VK_TAB.0 {
            q.focus = Some(q.bar.next_focus(q.focus, key_down(VK_SHIFT.0)));
            self.push_question_area();
            return;
        }
        if repeat {
            return;
        }
        let focus = q.focus;
        if vk == VK_ESCAPE.0 {
            self.answer(CloseChoice::Cancel);
        } else if vk == VK_RETURN.0 {
            self.answer(focus.map_or(CloseChoice::Save, choice_of));
        } else if vk == VK_SPACE.0
            && let Some(id) = focus
        {
            self.answer(choice_of(id));
        }
    }

    fn push_question_area(&mut self) {
        if let Some(r) = self.question_area() {
            self.parts.push(r);
        }
    }

    /// The question's motion at `now`, before a frame: what shows, and its buttons' looks.
    pub(super) fn update_question(&mut self, now: Instant) {
        let bar = self.question.as_ref().map(|q| &q.bar);
        self.question_motion.update(bar, now);
        if let Some(bar) = bar {
            self.question_looks.update(bar, now);
        }
    }

    /// Whether the question still moves at `now`: it opens, fades out or a button blends.
    pub(super) fn question_moving(&self, now: Instant) -> bool {
        self.question_motion.running(now) || self.question_looks.running(now)
    }

    /// Paints the question (and the one answered while it fades out) over everything.
    pub(super) fn paint_question(&self, p: &mut Painter<'_>, now: Instant) {
        let client = self.client_rect();
        let paint = |p: &mut Painter<'_>, bar: &Bar, motion: &Motion, focus| {
            let look = ClipLook {
                dark: self.dark,
                accent: self.accent,
                focus,
                motion,
                backdrop: &self.question_backdrop,
                behind: None,
            };
            paint_content_dialog(p, bar, client, &UNSAVED, &look);
        };
        if let Some((g, a)) = self.question_motion.ghost(now) {
            paint(p, &g, &Motion::flyout_appearing(a), None);
        }
        if let Some(q) = &self.question {
            let mut m = self.question_looks.motion(now);
            if let Some(a) = self.question_motion.live(now) {
                m.flyout_reveal = Some(a.opacity);
                m.flyout_slide = Some(a.slide);
            }
            paint(p, &q.bar, &m, q.focus);
        }
    }
}

/// Two questions are one that changed (a button's look).
pub(super) fn same(_: &Bar, _: &Bar) -> bool {
    true
}
