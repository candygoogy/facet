//! The bars' animations: every element that appears or
//! disappears uses its category's motion ([`MENU`], [`FLYOUT`], [`BAR`]), and buttons blend
//! between their hover, press and checked looks. Openings keep Snipping Tool's and WinUI's
//! timings (the mode menu revealed from its top, flyouts fading and sliding in, bars
//! sliding in as Windows' popups); everything closes or leaves over [`CLOSE`].
//!
//! Animations only change how things are painted. Layout, hit-testing and input always use
//! the final state, from the first frame: an element that goes is gone for input at once
//! and fades as a ghost ([`Appearing`]). An element that comes back while it still fades
//! out starts from where it got to, so nothing jumps. With Windows' "Animation effects"
//! off, every animation is over as soon as it starts.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::marks_motion::SelectionMotion;
use super::record_bar::RecordBarState;
use super::text_layer::Highlights;
use super::{
    Bar, Chip, Control, ControlId, ControlState, CopyFade, CopyFades, Flyout, KeyTips, Menu,
    Tooltip,
};
use snip_geometry::design::motion as table;
use snip_geometry::{Rect, RectF};

use super::looks::Inks;
use crate::easing::{
    accelerate, cubic_bezier, decelerate, decelerate_inverse, glide, glide_inverse, snipping_reveal,
};

/// How long the mode menu takes to be revealed from its top ([`snipping_reveal`]).
const MENU_OPEN: Duration = Duration::from_millis(table::LIST_MS);
/// How long a tool flyout takes to open, on `cubic-bezier(0, 0, 0, 1)` ([`decelerate`]):
/// the motion table's 167 ms, as the windows' command menus and the tray menu open
/// ([`COMMAND_MENU_OPEN`]), one opening for one kind of thing (WinUI's own menu flyout takes 250).
/// It fades in and slides [`FLYOUT_SLIDE_DIP`] from the toolbar's side meanwhile.
pub const FLYOUT_OPEN: Duration = Duration::from_millis(table::FAST_MS);
/// How far a tool flyout slides while it opens, in DIPs.
pub const FLYOUT_SLIDE_DIP: f32 = 8.0;
/// How long anything takes to close or leave: a menu fades out, a flyout or a bar fades out
/// and slides back the way it came. The flyout close (167 ms) is the same length as the
/// corner card's leaving. What only fades does so evenly over it ([`LEAVE_FADE`]), what
/// also moves is out in [`MOVING_FADE`]; what
/// moves or shrinks goes on Fluent's [`accelerate`] curve ([`LEAVE_MOVE`]): on accelerate a
/// fade hung at 88 % halfway and lost its last 44 % in three frames.
pub const CLOSE: Duration = Duration::from_millis(table::FAST_MS);
/// How an opacity leaves: evenly over [`CLOSE`].
const LEAVE_FADE: Opening = (CLOSE, linear);
/// How a slide, a reveal or a scale leaves: over [`CLOSE`] on [`accelerate`].
const LEAVE_MOVE: Opening = (CLOSE, accelerate);
/// How long an opacity takes, either way and evenly, while its element also moves: the
/// table's 83 ms, as Windows 11 fades a flyout or a bar that slides.
pub const MOVING_FADE: Duration = Duration::from_millis(table::MOVING_FADE_MS);
/// Each part's leave (opacity, slide, reveal) for what moves as it leaves over [`CLOSE`]:
/// its fade over [`MOVING_FADE`].
const LEAVE: [Opening; 3] = [(MOVING_FADE, linear), LEAVE_MOVE, LEAVE_MOVE];
/// The leave of what only fades (the mode menu, which stays where it is), and of the lens,
/// whose opacity is its size: evenly over [`CLOSE`].
const FADE_LEAVE: [Opening; 3] = [LEAVE_FADE, LEAVE_MOVE, LEAVE_MOVE];

/// How far a tool flyout opened `elapsed` ago is ([`FLYOUT_OPEN`], eased), or `None` once
/// it is fully open. With Windows' "Animation effects" off (`enabled` false) it is open at
/// once.
pub fn flyout_opening(elapsed: Duration, enabled: bool) -> Option<f32> {
    let t = progress(elapsed, FLYOUT_OPEN, enabled, decelerate);
    (t < 1.0).then_some(t)
}
/// How long a bar takes to slide in (the Quick markup toolbar, the colour picker's bar, the
/// capture bar): Windows' popup entrance (`TAS_SHOWPOPUP`, read from uxtheme's animation
/// data, which WinUI's `PopupThemeTransition` plays): a translate over 367 ms on
/// `cubic-bezier(0.1, 0.9, 0.2, 1)` ([`popup_slide`]). A bar's slide lands sooner, aimed past
/// its place ([`BAR`]).
pub const TOOLBAR_SLIDE: Duration = Duration::from_millis(table::POPUP_MS);
/// How long a bar takes to fade in, linear: the popup entrance's opacity step, 83 ms.
/// Windows starts it 83 ms in; snip starts it at once, so the bar shows from its first
/// frame (speed first).
pub(crate) const TOOLBAR_FADE: Duration = Duration::from_millis(table::FASTER_MS);
/// How far a bar slides while it enters or leaves, in DIPs: the toolbar from the
/// selection's side, the capture bar and the picker's bar from above.
pub const TOOLBAR_SLIDE_DIP: f32 = 8.0;
/// How far past its place a bar's slide aims as it enters, in DIPs ([`Category::land`]):
/// the table's landing, as every message that slides in.
const BAR_LAND_DIP: f32 = table::LAND_DIP;

/// What is left of a slide `way` DIPs long once `t` (0.0 to 1.0, eased) of it has gone,
/// aimed [`table::LAND_DIP`] past its place and stopping there: 1.0 at the start, 0.0 in
/// place, which it reaches at a steady pace rather than on the curve's long tail. The
/// messages that drop in land with it (the toast beside a bar, the messages over a
/// full-screen game), as the bars, the toast window and the corner card do.
pub(crate) fn landed_left(t: f32, way: f32) -> f32 {
    if way <= 0.0 {
        return 0.0;
    }
    let t = t.clamp(0.0, 1.0);
    (((way + table::LAND_DIP) * (1.0 - t) - table::LAND_DIP) / way).max(0.0)
}

/// Windows' popup entrance curve, `cubic-bezier(0.1, 0.9, 0.2, 1)`.
pub(crate) fn popup_slide(t: f32) -> f32 {
    let [x1, y1, x2, y2] = table::POPUP;
    cubic_bezier(x1, y1, x2, y2, t)
}

fn linear(t: f32) -> f32 {
    t.clamp(0.0, 1.0)
}

/// How far an element is into view, each part 0.0 (out) to 1.0 (in place).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Appear {
    /// Its opacity.
    pub opacity: f32,
    /// How far its slide is: 0.0 a slide's length away, 1.0 in place.
    pub slide: f32,
    /// The share of its height shown from its top (the mode menu's reveal).
    pub reveal: f32,
}

impl Appear {
    /// In place, fully shown.
    pub const IN: Appear = Appear {
        opacity: 1.0,
        slide: 1.0,
        reveal: 1.0,
    };

    fn get(&self, i: usize) -> f32 {
        [self.opacity, self.slide, self.reveal][i]
    }

    fn set(&mut self, i: usize, v: f32) {
        match i {
            0 => self.opacity = v,
            1 => self.slide = v,
            _ => self.reveal = v,
        }
    }
}

/// One part's opening: how long, on which curve.
type Opening = (Duration, fn(f32) -> f32);

/// How one kind of element appears and goes.
#[derive(Debug, Clone, Copy)]
pub struct Category {
    /// How it looks the moment it begins to appear.
    start: Appear,
    /// Each part's opening (opacity, slide, reveal): its length and curve.
    open: [Opening; 3],
    /// Where closing takes each part; `None`: held.
    close_to: [Option<f32>; 3],
    /// Each part's closing (opacity, slide, reveal): [`LEAVE`] but for [`BLEND`] and
    /// [`TIP`].
    close: [Opening; 3],
    /// How far past its place its slide aims as it opens, as a share of the slide's length:
    /// it stops in place, which it reaches at a steady pace. Drawn on whole pixels, a slide
    /// eased all the way in takes its last 1-pixel step long after the one before, a tick
    /// into place: on Windows' popup curve 16 or 17 refreshes (70 ms at 240 Hz). 0.0: it
    /// eases all the way in.
    land: f32,
}

/// A drop-down menu (the mode menu, More tools, the picker's format menu): revealed from
/// its top over 204 ms on [`snipping_reveal`] (Snipping Tool's), no fade or
/// slide; it fades out over [`CLOSE`].
pub const MENU: Category = Category {
    start: Appear {
        opacity: 1.0,
        slide: 1.0,
        reveal: 0.0,
    },
    open: [
        (MENU_OPEN, snipping_reveal),
        (MENU_OPEN, snipping_reveal),
        (MENU_OPEN, snipping_reveal),
    ],
    close_to: [Some(0.0), None, None],
    close: FADE_LEAVE,
    land: 0.0,
};

/// How far past its place a flyout's opening slide aims, in DIPs: half its slide.
const FLYOUT_LAND_DIP: f32 = table::FLYOUT_LAND_DIP;

/// A flyout (tools, colours, "…", the text menu, the clip window's volume flyout and GIF
/// panel): fades in over 83 ms, linear, and slides from its button's side over [`FLYOUT_OPEN`], its slide
/// aimed [`FLYOUT_LAND_DIP`] past its place and stopping there, so on whole pixels it is in
/// place early in its fade without a late last step; fades out over 83 ms and slides back over
/// [`CLOSE`].
pub const FLYOUT: Category = Category {
    start: Appear {
        opacity: 0.0,
        slide: 0.0,
        reveal: 1.0,
    },
    open: [
        (MOVING_FADE, linear),
        (FLYOUT_OPEN, decelerate),
        (Duration::ZERO, linear),
    ],
    close_to: [Some(0.0), Some(0.0), None],
    close: LEAVE,
    land: FLYOUT_LAND_DIP / FLYOUT_SLIDE_DIP,
};

/// A layout that opens out and folds back in place (the clip window's trim mode): its
/// slide is how far it has opened, over [`FLYOUT_OPEN`] on [`decelerate`], and back over
/// [`CLOSE`] on [`accelerate`]. It changes size rather than place, so it eases all the way,
/// and it never fades: a fade out would end it with the layout still open, which then
/// snapped shut.
pub const UNFOLD: Category = Category {
    start: Appear {
        opacity: 1.0,
        slide: 0.0,
        reveal: 1.0,
    },
    close_to: [None, Some(0.0), None],
    land: 0.0,
    ..FLYOUT
};

/// How long a content dialog's scale takes to settle as it shows: WinUI's ContentDialog,
/// `ControlNormalAnimationDuration` on `ControlFastOutSlowInKeySpline`.
pub const DIALOG_SCALE_IN: Duration = Duration::from_millis(table::NORMAL_MS);
/// How long its scale takes to grow back as it hides: `ControlFastAnimationDuration`, on
/// the same curve.
pub const DIALOG_SCALE_OUT: Duration = Duration::from_millis(table::FAST_MS);
/// How long its opacity (the smoke with it) takes either way, linear:
/// `ControlFasterAnimationDuration`.
pub const DIALOG_FADE: Duration = Duration::from_millis(table::FASTER_MS);

/// A content dialog (the editor's unsaved question, the clip window's delete and GIF
/// prompts), as WinUI's ContentDialog template plays it: it fades in over [`DIALOG_FADE`],
/// linear, its smoke with it, while it settles from 1.05 times its size over
/// [`DIALOG_SCALE_IN`] on [`decelerate`]; it fades out over [`DIALOG_FADE`] while it grows
/// back towards 1.05 over [`DIALOG_SCALE_OUT`], gone for input at once. Its slide is how
/// far its scale has settled. Once faded out it is gone, whatever its scale.
pub const DIALOG: Category = Category {
    start: Appear {
        opacity: 0.0,
        slide: 0.0,
        reveal: 1.0,
    },
    open: [
        (DIALOG_FADE, linear),
        (DIALOG_SCALE_IN, decelerate),
        (Duration::ZERO, linear),
    ],
    close_to: [Some(0.0), Some(0.0), None],
    close: [
        (DIALOG_FADE, linear),
        (DIALOG_SCALE_OUT, decelerate),
        (DIALOG_SCALE_OUT, decelerate),
    ],
    land: 0.0,
};

/// A bar (the capture bar, the Quick markup toolbar, the colour picker's bar, the crop
/// bar): Windows' popup entrance, fading in over 83 ms and sliding on its 367 ms curve, aimed
/// 5 DIPs past its place so it lands on whole pixels at a steady pace, within the fade; it
/// fades out and slides back over [`CLOSE`].
pub const BAR: Category = Category {
    start: Appear {
        opacity: 0.0,
        slide: 0.0,
        reveal: 1.0,
    },
    open: [
        (TOOLBAR_FADE, linear),
        (TOOLBAR_SLIDE, popup_slide),
        (Duration::ZERO, linear),
    ],
    close_to: [Some(0.0), Some(0.0), None],
    close: LEAVE,
    land: BAR_LAND_DIP / TOOLBAR_SLIDE_DIP,
};

/// The magnifier while selecting: it fades in over 83 ms as a bar does (the
/// popup fade, no slide) and fades out evenly over [`CLOSE`].
pub const LOUPE: Category = Category {
    start: Appear {
        opacity: 0.0,
        slide: 1.0,
        reveal: 1.0,
    },
    open: [
        (TOOLBAR_FADE, linear),
        (Duration::ZERO, linear),
        (Duration::ZERO, linear),
    ],
    close_to: [Some(0.0), None, None],
    close: FADE_LEAVE,
    land: 0.0,
};

/// The lens while selecting: it grows out of the pixels
/// as it fades in, both over 167 ms on [`decelerate`], and leaves the same way over
/// [`CLOSE`], evenly as every fade out. Its opacity is also how far it has grown
/// ([`crate::LensMotion`]), so it shrinks evenly too.
pub const LENS: Category = Category {
    start: Appear {
        opacity: 0.0,
        slide: 1.0,
        reveal: 1.0,
    },
    open: [
        (Duration::from_millis(table::FAST_MS), decelerate),
        (Duration::ZERO, linear),
        (Duration::ZERO, linear),
    ],
    close_to: [Some(0.0), None, None],
    close: FADE_LEAVE,
    land: 0.0,
};

/// A row whose buttons change in place (the editor's command row turning into the crop
/// bar): the old buttons blend into the new as one button blends into a new look, over
/// 83 ms on [`decelerate`], without a slide.
pub const BLEND: Category = Category {
    start: Appear {
        opacity: 0.0,
        slide: 1.0,
        reveal: 1.0,
    },
    open: [
        (STATE_BLEND, decelerate),
        (Duration::ZERO, linear),
        (Duration::ZERO, linear),
    ],
    close_to: [Some(0.0), None, None],
    close: [(STATE_BLEND, decelerate); 3],
    land: 0.0,
};

/// A tooltip, or a hint beside the pointer: it fades in and out over [`HINT_FADE`],
/// linear, as WinUI's ToolTip template plays Windows' `TAS_FADEIN` and `TAS_FADEOUT`. One
/// that replaces another still shown takes its place without a new fade.
pub const TIP: Category = Category {
    start: Appear {
        opacity: 0.0,
        slide: 1.0,
        reveal: 1.0,
    },
    open: [
        (HINT_FADE, linear),
        (Duration::ZERO, linear),
        (Duration::ZERO, linear),
    ],
    close_to: [Some(0.0), None, None],
    close: [(HINT_FADE, linear); 3],
    land: 0.0,
};

/// How long the bars take to fade out where something takes their place at once: the Text
/// extractor's bars, at the moment the "Text copied" toast comes in over them.
/// WinUI's `ControlFasterAnimationDuration`, on
/// [`decelerate`] (fast out): mostly gone in the first frames, so the toast never shows
/// over them (on `accelerate` they were still at 0.83 when the toast was at 0.30).
pub const QUICK_LEAVE: Duration = Duration::from_millis(table::FASTER_MS);

/// How long a command menu (the tray menu) takes to fade in and slide into place: the
/// motion table's 167 ms, shared with the windows' command menus. The overlay's and editor's
/// flyouts open in the same time ([`FLYOUT_OPEN`]).
pub const COMMAND_MENU_OPEN: Duration = Duration::from_millis(table::FAST_MS);

/// The opacity of what fades out over [`QUICK_LEAVE`], `elapsed` after it began; `None`
/// once gone, and at once with Windows' "Animation effects" off (`enabled` false).
pub fn quick_leave(elapsed: Duration, enabled: bool) -> Option<f32> {
    let t = progress(elapsed, QUICK_LEAVE, enabled, decelerate);
    (t < 1.0).then_some(1.0 - t)
}

/// How close to its target a part of an appearing element counts as there: a thousandth
/// of an opacity, or of a slide (under a hundredth of a DIP).
const STILL: f32 = 1e-3;

/// Whether one element shows, and how far it is into its appearing or going.
#[derive(Debug, Clone, Copy)]
pub struct Presence {
    category: Category,
    enabled: bool,
    shown: bool,
    /// When it last began to appear or go (`None`: settled, or animations are off).
    since: Option<Instant>,
    /// How it looked then: each part moves from there.
    from: Appear,
}

impl Presence {
    /// Not shown, settled. `enabled` is Windows' "Animation effects" setting.
    pub const fn new(category: Category, enabled: bool) -> Presence {
        Presence {
            category,
            enabled,
            shown: false,
            since: None,
            from: category.start,
        }
    }

    /// Shown, settled: it moves only once it goes. `enabled` is Windows' "Animation
    /// effects" setting.
    pub const fn shown_at_once(category: Category, enabled: bool) -> Presence {
        Presence {
            category,
            enabled,
            shown: true,
            since: None,
            from: Appear::IN,
        }
    }

    /// Whether it shows (or is on its way in).
    pub fn shown(&self) -> bool {
        self.shown
    }

    /// Windows' "Animation effects" turned `on` or off while it lives: turned off, it is
    /// where it was going at once (in place, or gone); turned on, nothing replays.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.since = None;
        }
    }

    /// It begins to appear (`true`) or to go, at `now`, from how it looks then: turning
    /// back halfway starts from where it got to.
    pub fn set(&mut self, shown: bool, now: Instant) {
        if shown == self.shown {
            return;
        }
        self.from = self.at(now).unwrap_or(if self.shown {
            Appear::IN
        } else {
            self.category.start
        });
        self.shown = shown;
        self.since = self.enabled.then_some(now);
    }

    /// How it looks at `now` while it moves; `None` once settled (in place when shown, gone
    /// when not).
    pub fn at(&self, now: Instant) -> Option<Appear> {
        let since = self.since?;
        let elapsed = now.saturating_duration_since(since);
        let mut a = self.from;
        let done = if self.shown {
            let mut done = true;
            for i in 0..3 {
                let (length, curve) = self.category.open[i];
                let f = self.from.get(i);
                if (1.0 - f).abs() < STILL {
                    // Already there: nothing to wait for (a slide with no way to go kept
                    // frames running for its 367 ms after everything else had settled).
                    a.set(i, 1.0);
                    continue;
                }
                let t = progress(elapsed, length, true, curve);
                let land = if i == 1 { self.category.land } else { 0.0 };
                if land > 0.0 {
                    // What is left of the way, aimed `land` past its place, stops there.
                    let way = 1.0 - f;
                    let left = ((1.0 - t) * (way + land) - land).max(0.0);
                    done &= left == 0.0;
                    a.set(i, 1.0 - left);
                    continue;
                }
                done &= t >= 1.0;
                a.set(i, f + (1.0 - f) * t);
            }
            done
        } else {
            let mut done = true;
            for i in 0..3 {
                if let Some(to) = self.category.close_to[i] {
                    let (length, curve) = self.category.close[i];
                    let f = self.from.get(i);
                    if (to - f).abs() < STILL {
                        a.set(i, to);
                        continue;
                    }
                    let t = progress(elapsed, length, true, curve);
                    done &= t >= 1.0;
                    a.set(i, f + (to - f) * t);
                }
            }
            // Faded out, it is gone: what else still moves can no longer be seen.
            done || (self.category.close_to[0] == Some(0.0) && a.opacity <= 0.0)
        };
        (!done).then_some(a)
    }

    /// Whether it still moves at `now`.
    pub fn running(&self, now: Instant) -> bool {
        self.at(now).is_some()
    }
}

/// An element of one category that comes and goes (a menu, a flyout, a bar): the one
/// shown, and the one going, which is gone for input but still fades out as a ghost. Told
/// what shows at each frame ([`Appearing::update`]); an element replaced by another of a
/// different kind (`same` false) goes while the new one comes.
#[derive(Debug, Clone)]
pub struct Appearing<T> {
    live: Presence,
    /// A copy of what shows, kept up to date without allocating while it stays the same
    /// size: what fades out once it goes.
    shown: Option<T>,
    ghost: Option<(Arc<T>, Presence)>,
    same: fn(&T, &T) -> bool,
}

impl<T: Clone + PartialEq> Appearing<T> {
    /// Nothing shown yet. `enabled` is Windows' "Animation effects" setting; `same` tells
    /// whether two elements are one that changed (a menu's highlight) rather than two.
    pub fn new(category: Category, enabled: bool, same: fn(&T, &T) -> bool) -> Appearing<T> {
        Appearing {
            live: Presence::new(category, enabled),
            shown: None,
            ghost: None,
            same,
        }
    }

    /// What shows at `now` (`None`: nothing): it appears, stays, or goes.
    pub fn update(&mut self, current: Option<&T>, now: Instant) {
        if self.ghost.as_ref().is_some_and(|(_, p)| !p.running(now)) {
            self.ghost = None;
        }
        let Some(c) = current else {
            self.leave(now);
            return;
        };
        let replaced = self.shown.as_ref().is_some_and(|s| !(self.same)(s, c));
        if let Some(s) = self.shown.as_mut().filter(|_| !replaced) {
            if s != c {
                s.clone_from(c);
            }
            return;
        }
        // Coming back while it fades out: from where it got to.
        let back = match self.ghost.take() {
            Some((g, p)) if (self.same)(&g, c) => Some(p),
            other => {
                self.ghost = other;
                None
            }
        };
        if replaced {
            self.leave(now);
        }
        if let Some(p) = back {
            self.live = p;
        }
        self.live.set(true, now);
        self.shown = Some(c.clone());
    }

    /// `current` shows from now on without an entrance: an element that rides its window's
    /// own opening (the editor's command row, opened with the window by Windows).
    pub fn show_at_once(&mut self, current: &T) {
        self.live = Presence::new(self.live.category, self.live.enabled);
        self.live.shown = true;
        self.shown = Some(current.clone());
        self.ghost = None;
    }

    /// Whether something shows (or is on its way in).
    pub fn showing(&self) -> bool {
        self.shown.is_some()
    }

    /// Windows' "Animation effects" turned `on` or off ([`Presence::set_enabled`]): turned
    /// off, what shows is in place and what goes is gone at once.
    pub fn set_enabled(&mut self, on: bool) {
        self.live.set_enabled(on);
        if !on {
            self.ghost = None;
        }
    }

    /// What showed goes at `now`: it fades out from how it looks.
    pub fn leave(&mut self, now: Instant) {
        let Some(s) = self.shown.take() else { return };
        let mut p = self.live;
        p.set(false, now);
        self.live = Presence::new(p.category, p.enabled);
        if p.running(now) {
            self.ghost = Some((Arc::new(s), p));
        }
    }

    /// How what shows looks at `now` while it appears; `None` when in place or with none.
    pub fn live(&self, now: Instant) -> Option<Appear> {
        self.shown.as_ref().and(self.live.at(now))
    }

    /// What went and still fades out at `now`, and how it looks.
    pub fn ghost(&self, now: Instant) -> Option<(Arc<T>, Appear)> {
        let (g, p) = self.ghost.as_ref()?;
        p.at(now).map(|a| (Arc::clone(g), a))
    }

    /// Whether anything still moves at `now`.
    pub fn running(&self, now: Instant) -> bool {
        self.live(now).is_some() || self.ghost.as_ref().is_some_and(|(_, p)| p.running(now))
    }
}

/// Each QR code keeps its own tooltip fade. Chip rows are in scan order,
/// with gaps where the drawing hides a code. A gap keeps its slot until
/// the fade ends, so undo can turn the same fade round.
#[derive(Debug, Clone)]
pub struct ChipAnimations {
    enabled: bool,
    slots: Vec<Appearing<Chip>>,
}

impl ChipAnimations {
    /// No scan yet. Follow Windows' "Animation effects".
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            slots: Vec::new(),
        }
    }

    /// Turning animations off settles live chips and drops ghosts at once.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        for slot in &mut self.slots {
            slot.set_enabled(on);
        }
    }

    /// The chips shown this frame, in code order.
    pub fn update(&mut self, chips: &[Chip], now: Instant) {
        if chips.is_empty() && self.slots.is_empty() {
            return;
        }
        let mut shown = [false; 256];
        for chip in chips {
            let ControlId::QrCopy(index) = chip.copy.id else {
                continue;
            };
            let index = usize::from(index);
            while self.slots.len() <= index {
                // Another scan's code in the same place is another chip.
                let same = |a: &Chip, b: &Chip| (a.kind, &a.label) == (b.kind, &b.label);
                self.slots.push(Appearing::new(TIP, self.enabled, same));
            }
            shown[index] = true;
            self.slots[index].update(Some(chip), now);
        }
        for (slot, &shown) in self.slots.iter_mut().zip(&shown) {
            if !shown {
                slot.update(None, now);
            }
        }
        while self
            .slots
            .last()
            .is_some_and(|s| !s.showing() && s.ghost.is_none())
        {
            self.slots.pop();
        }
    }

    /// The opacity of a chip coming in, or `None` if it is in place.
    pub fn live(&self, chip: &Chip, now: Instant) -> Option<f32> {
        let ControlId::QrCopy(i) = chip.copy.id else {
            return None;
        };
        Some(self.slots.get(usize::from(i))?.live(now)?.opacity)
    }

    /// Chips that have left for input and are still fading out.
    pub fn ghosts(&self, now: Instant) -> impl Iterator<Item = (Arc<Chip>, f32)> + '_ {
        self.slots
            .iter()
            .filter_map(move |s| s.ghost(now).map(|(c, a)| (c, a.opacity)))
    }

    /// Whether a chip still needs another frame.
    pub fn running(&self, now: Instant) -> bool {
        self.slots.iter().any(|s| s.running(now))
    }
}

/// How far a bar's entrance or leaving is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Entrance {
    /// Its opacity, 0.0 to 1.0.
    pub opacity: f32,
    /// How far its slide is, 0.0 to 1.0 (eased).
    pub slide: f32,
}

impl From<Appear> for Entrance {
    fn from(a: Appear) -> Entrance {
        Entrance {
            opacity: a.opacity,
            slide: a.slide,
        }
    }
}

/// How long a button or menu item takes to blend into a new look (decelerate): WinUI's
/// button brush transition.
const STATE_BLEND: Duration = Duration::from_millis(table::FASTER_MS);
/// The selection's outline pulse when a press outside it is held back: a neutral glow that rises
/// over WinUI's `ControlFasterAnimationDuration` (83 ms) and falls over
/// `ControlNormalAnimationDuration` (250 ms), both on Fluent's "Fast Out, Slow In" curve,
/// cubic-bezier(0, 0, 0, 1) ([`decelerate`]): it drops quickly, then fades out.
const PULSE_IN: Duration = Duration::from_millis(table::FASTER_MS);
const PULSE_OUT: Duration = Duration::from_millis(table::NORMAL_MS);
/// With Windows' "Animation effects" off, the glow shows at once for this long.
const PULSE_STILL: Duration = Duration::from_millis(table::NORMAL_MS);
/// How long a hint beside the pointer takes to fade in or out, linear: Windows' own
/// `TAS_FADEIN` and `TAS_FADEOUT` (uxtheme's animation data, which WinUI's
/// `FadeInThemeAnimation` and `FadeOutThemeAnimation` play in its ToolTip template).
pub const HINT_FADE: Duration = Duration::from_millis(table::FAST_MS);

/// The hint's opacity: linear from `from` at `since` to `to` (0.0 or 1.0) at the rate of
/// [`HINT_FADE`] for the whole way, which DirectComposition runs without repaints
/// ([`HintOpacity::curve`]). Two held opacities of the same value are equal whenever they
/// began.
#[derive(Debug, Clone, Copy)]
pub struct HintOpacity {
    /// Its opacity at `since`.
    pub from: f32,
    /// Where it goes and stays.
    pub to: f32,
    /// When it set off from `from`.
    pub since: Instant,
}

impl PartialEq for HintOpacity {
    fn eq(&self, other: &HintOpacity) -> bool {
        self.from.to_bits() == other.from.to_bits()
            && self.to.to_bits() == other.to.to_bits()
            && (self.from == self.to || self.since == other.since)
    }
}

impl HintOpacity {
    /// In full from `now`.
    pub fn full(now: Instant) -> HintOpacity {
        HintOpacity {
            from: 1.0,
            to: 1.0,
            since: now,
        }
    }

    fn length(from: f32, to: f32) -> Duration {
        HINT_FADE.mul_f32((to - from).abs().min(1.0))
    }

    /// Its opacity at `now`.
    pub fn at(&self, now: Instant) -> f32 {
        let length = Self::length(self.from, self.to).as_secs_f32();
        let t = now.saturating_duration_since(self.since).as_secs_f32();
        let k = if length > 0.0 {
            (t / length).min(1.0)
        } else {
            1.0
        };
        self.from + (self.to - self.from) * k
    }

    /// Whether it reached `to` by `now`.
    pub fn done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= Self::length(self.from, self.to)
    }

    /// The linear curve DirectComposition runs from `since`: held at `to` when `from == to`.
    pub fn curve(&self) -> crate::easing::CubicCurve {
        let length = Self::length(self.from, self.to).as_secs_f64();
        let pieces = if length > 0.0 {
            vec![crate::easing::CubicPiece {
                begin: 0.0,
                constant: self.from,
                linear: (self.to - self.from).signum() / HINT_FADE.as_secs_f32(),
                quadratic: 0.0,
                cubic: 0.0,
            }]
        } else {
            Vec::new()
        };
        crate::easing::CubicCurve {
            pieces,
            duration: length,
            end: self.to,
        }
    }
}

/// `now` moved back by `share` of [`HINT_FADE`]: when a linear fade that has `share` of
/// its way behind it at `now` began.
fn back_by(now: Instant, share: f32) -> Instant {
    now.checked_sub(HINT_FADE.mul_f32(share.clamp(0.0, 1.0)))
        .unwrap_or(now)
}

/// How far an animation of `length` is after `elapsed`, eased by `curve`: 0.0 at the
/// start, 1.0 once over. Always 1.0 when animations are off.
pub(crate) fn progress(
    elapsed: Duration,
    length: Duration,
    enabled: bool,
    curve: fn(f32) -> f32,
) -> f32 {
    if !enabled || length.is_zero() {
        return 1.0;
    }
    curve(elapsed.as_secs_f32() / length.as_secs_f32())
}

/// The look a bar button is painted with: an open drop-down looks pressed.
pub(crate) fn shown_state(bar: &Bar, c: &Control) -> ControlState {
    if c.id == bar.menu.button && bar.menu.open {
        ControlState::Pressed
    } else {
        c.state
    }
}

/// The look of a menu item's background: `Hovered` while highlighted, `Normal` otherwise.
pub(crate) fn item_state(bar: &Bar, item: &Control) -> ControlState {
    menu_item_state(&bar.menu, item)
}

/// [`item_state`] in `menu` (a closing menu's ghost keeps its highlight as it fades).
pub(crate) fn menu_item_state(menu: &Menu, item: &Control) -> ControlState {
    if menu.open && menu.highlight == Some(item.id) {
        ControlState::Hovered
    } else {
        ControlState::Normal
    }
}

/// A button blending from an old look into its current one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blend {
    /// The button or menu item.
    pub id: ControlId,
    /// The look it blends from.
    pub from: ControlState,
    /// How far the blend is, 0.0 to 1.0 (eased).
    pub t: f32,
}

/// How far a drop-down's chevron dips while its button is pressed, in DIPs (WinUI's
/// DropDownButton and ComboBox chevron).
pub const DIP_DIP: f32 = table::CHEVRON_DIP;
/// The dip's way down, on a press, and back up, on the release (decelerate both ways).
const DIP_DOWN: Duration = Duration::from_millis(table::FASTER_MS);
const DIP_UP: Duration = Duration::from_millis(table::FAST_MS);

/// One chevron's dip: from where it was to down (1.0) or up (0.0), since then.
#[derive(Debug, Clone, Copy)]
struct Dip {
    id: ControlId,
    from: f32,
    to: f32,
    since: Instant,
}

/// The drop-down chevrons' dips ([`DIP_DIP`]): a chevron goes down over [`DIP_DOWN`] while
/// its button is pressed and back over [`DIP_UP`] when released, from wherever it got to.
/// Paint only; hit-testing is untouched. At once with "Animation effects" off.
#[derive(Debug, Clone)]
pub(crate) struct Dips {
    dips: Vec<Dip>,
    enabled: bool,
}

impl Dips {
    pub(crate) fn new(enabled: bool) -> Dips {
        Dips {
            dips: Vec::new(),
            enabled,
        }
    }

    /// Windows' "Animation effects" turned `on` or off: each chevron is where it goes.
    pub(crate) fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            for d in &mut self.dips {
                d.from = d.to;
            }
            self.dips.retain(|d| d.to > 0.0);
        }
    }

    fn at(&self, d: &Dip, now: Instant) -> f32 {
        let length = if d.to > d.from { DIP_DOWN } else { DIP_UP };
        let t = progress(
            now.saturating_duration_since(d.since),
            length,
            self.enabled,
            decelerate,
        );
        d.from + (d.to - d.from) * t
    }

    /// The buttons' looks now: a chevron's button pressed dips, released comes back.
    pub(crate) fn update(
        &mut self,
        looks: impl Iterator<Item = (ControlId, ControlState)>,
        now: Instant,
    ) {
        for (id, state) in looks {
            if !super::paint::has_chevron(id) {
                continue;
            }
            let to = if state == ControlState::Pressed {
                1.0
            } else {
                0.0
            };
            match self.dips.iter().position(|d| d.id == id) {
                Some(i) if self.dips[i].to != to => {
                    let from = self.at(&self.dips[i], now);
                    self.dips[i] = Dip {
                        id,
                        from,
                        to,
                        since: now,
                    };
                }
                Some(_) => {}
                None if to > 0.0 => self.dips.push(Dip {
                    id,
                    from: 0.0,
                    to,
                    since: now,
                }),
                None => {}
            }
        }
        let enabled = self.enabled;
        self.dips.retain(|d| {
            d.to > 0.0 || {
                let t = progress(
                    now.saturating_duration_since(d.since),
                    DIP_UP,
                    enabled,
                    decelerate,
                );
                t < 1.0
            }
        });
    }

    /// Whether `d` still moves at `now`.
    fn moving(&self, d: &Dip, now: Instant) -> bool {
        let length = if d.to > d.from { DIP_DOWN } else { DIP_UP };
        d.from != d.to
            && progress(
                now.saturating_duration_since(d.since),
                length,
                self.enabled,
                decelerate,
            ) < 1.0
    }

    /// Each chevron still moving at `now`, and how far down it is.
    pub(crate) fn shown(&self, now: Instant) -> Vec<(ControlId, f32)> {
        self.dips
            .iter()
            .filter(|d| self.moving(d, now))
            .map(|d| (d.id, self.at(d, now)))
            .collect()
    }

    /// Whether a chevron still moves at `now`.
    pub(crate) fn running(&self, now: Instant) -> bool {
        self.dips.iter().any(|d| self.moving(d, now))
    }
}

/// How long the standing mark-up toolbar takes to morph into the counting record bar during
/// combined capture mode's recording hand-off, on [`glide`].
pub const RECORD_MORPH_MS: u64 = table::RECORD_MORPH_MS;

/// How far that morph is `elapsed_ms` after it began, on [`glide`]: 1.0 once there.
pub fn record_morph_share(elapsed_ms: f32) -> f32 {
    glide((elapsed_ms / RECORD_MORPH_MS as f32).clamp(0.0, 1.0))
}

/// How long the selection outline, brackets and pills take to fade out into the arriving
/// accent recording border during a recording hand-off.
pub const MARKS_EXIT_MS: u64 = table::FAST_MS;

/// The standing mark-up toolbar morphing into the counting record bar during combined capture
/// mode's recording hand-off.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordMorph {
    /// The standing mark-up toolbar where it stood when Record was pressed.
    pub from: Arc<Bar>,
    /// The target counting record bar laid out at its exact screen rectangle.
    pub to: Arc<Bar>,
    /// The record bar's initial counting-down state (`00:00`, sound and mic switches).
    pub state: RecordBarState,
    /// Eased progress ([`glide`]), 0.0 at `from` to 1.0 at `to`.
    pub t: f32,
}

impl RecordMorph {
    /// Interpolated panel bounds at `self.t` (clamped to `0.0..=1.0`, NaN as `0.0`).
    pub fn panel(&self) -> RectF {
        lerp_rect(self.from.rect, self.to.rect, self.t)
    }
}

/// A standing overlay strip (Quick mark-up toolbar <-> Start bar) morphing in place over
/// [`MORPH`] (250 ms on [`glide`]), synchronized with the top capture bar's Photo/Video relay.
#[derive(Debug, Clone, PartialEq)]
pub struct StripMorph {
    /// The strip as it stood before the Photo/Video switch.
    pub from: Arc<Bar>,
    /// Eased progress (`open`), 0.0 at `from` to 1.0 at the current strip.
    pub t: f32,
}

impl StripMorph {
    /// Interpolated panel bounds at `self.t` (clamped to `0.0..=1.0`, NaN as `0.0`).
    pub fn panel(&self, to: &Bar) -> RectF {
        lerp_rect(self.from.rect, to.rect, self.t)
    }
}

/// The bars' animations at one moment, ready to paint. [`Motion::SETTLED`] paints
/// everything in its final state. Ghosts are shared, not copied, from frame to frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Motion {
    /// The share of the open menu's height shown from its top while it opens, 0.0 to 1.0;
    /// `None`: shown fully when open, not at all when closed.
    pub menu_reveal: Option<f32>,
    /// The open menu's opacity while it comes back during its fade out; `None`: opaque.
    pub menu_fade: Option<f32>,
    /// A menu that closed and still fades out ([`MENU`]), and how it looks.
    pub menu_ghost: Option<(Arc<Menu>, Appear)>,
    /// The buttons still blending into their current look.
    pub blends: Vec<Blend>,
    /// How far an open tool flyout's opening is, 0.0 to 1.0 (eased): it fades in and slides
    /// from the toolbar's side ([`flyout_opening`]); `None`: shown fully. Its opacity, and
    /// its slide too unless [`Motion::flyout_slide`] says otherwise.
    pub flyout_reveal: Option<f32>,
    /// How far the open flyout's slide is, 0.0 a slide's length away to 1.0 in place, while
    /// [`Motion::flyout_reveal`] is `Some`; `None`: as far as its opacity. They part when it
    /// comes back while it closes: the slide leaves on [`accelerate`], the opacity evenly.
    pub flyout_slide: Option<f32>,
    /// A flyout that closed and still fades out and slides back ([`FLYOUT`]), and how it
    /// looks: its opacity and its slide ([`Motion::flyout_appearing`]).
    pub flyout_ghost: Option<(Arc<Flyout>, Appear)>,
    /// The Quick markup toolbar's entrance while it fades and slides in from the
    /// selection's side ([`BAR`]); `None`: shown fully.
    pub toolbar_entrance: Option<Entrance>,
    /// A toolbar that went and still fades out, sliding back to the selection's side.
    pub toolbar_ghost: Option<(Arc<Bar>, Entrance)>,
    /// The bar's own entrance (the capture bar, the colour picker's bar), sliding down from
    /// above ([`BAR`]); `None`: in place.
    pub bar_entrance: Option<Entrance>,
    /// A bar that went or was replaced (the capture bar by the picker's) and still fades
    /// out, sliding back up.
    pub bar_ghost: Option<(Arc<Bar>, Entrance)>,
    /// The bar is away ([`BarAnimations::set_bar_away`]): it is not painted, only its ghost
    /// while that fades out.
    pub bar_away: bool,
    /// The tooltip's opacity while it fades in ([`TIP`]); `None`: opaque.
    pub tooltip_fade: Option<f32>,
    /// A tooltip that went and still fades out, and its opacity.
    pub tooltip_ghost: Option<(Arc<Tooltip>, f32)>,
    /// The access keys' tips' opacity while they fade in ([`TIP`], as a tooltip);
    /// `None`: opaque.
    pub key_tips_fade: Option<f32>,
    /// Key tips that went and still fade out, and their opacity.
    pub key_tips_ghost: Option<(Arc<KeyTips>, f32)>,
    /// Scan text's highlights' opacity while they fade in ([`TIP`]); `None`: opaque.
    pub words_fade: Option<f32>,
    /// Highlights that went (Scan text turned off, or replaced by a new scan's) and still
    /// fade out, and their opacity.
    pub words_ghost: Option<(Arc<Highlights>, f32)>,
    /// Opacity of each QR chip coming in, keyed by its Copy button. The rest are opaque.
    pub chips_fade: Vec<(ControlId, f32)>,
    /// Chips that went and still fade out, and their opacity.
    pub chips_ghost: Vec<(Arc<Chip>, f32)>,
    /// How strongly the selection's outline glows, 0.0 to 1.0, while it pulses; `None`
    /// when it does not.
    pub border_flash: Option<f32>,
    /// The opacity of the hint beside the pointer while it fades in or out, 0.0 to 1.0;
    /// `None`: shown fully while there is one.
    pub hint_fade: Option<f32>,
    /// The copy buttons whose glyph still cross-fades with the check ([`CopyFades`]).
    pub copy_fades: Vec<CopyFade>,
    /// The capture bar changing between its Photo and Video layouts ([`MORPH`]); `None`
    /// when it does not.
    pub bar_morph: Option<Morph>,
    /// The buttons whose glyph still cross-fades into a new one ([`fades_glyph`]): each
    /// with the glyph it had and how far the change is, 0.0 to 1.0 (eased).
    pub glyph_fades: Vec<(ControlId, char, f32)>,
    /// The open flyout's rows and swatches still blending into their current look
    /// ([`crate::FlyoutLooks`]): kept apart from [`Motion::blends`], the bars' buttons.
    pub flyout_blends: Vec<Blend>,
    /// The open flyout's switches while they move ([`crate::SwitchMotion`]): each with
    /// how it looks.
    pub knobs: Vec<(ControlId, super::paint::SwitchLook)>,
    /// The open flyout's slider thumb while its accent centre grows or shrinks: its radius
    /// in DIPs ([`crate::FlyoutLooks`]); `None`: the radius of its state.
    pub flyout_thumb: Option<f32>,
    /// The open flyout's segmented control while its raised thumb glides: the thumb's
    /// continuous segment index ([`crate::segment_glide`]); `None`: on the chosen segment.
    pub flyout_segment: Option<f32>,
    /// Independent aspect segment in Frame.
    pub frame_ratio: Option<f32>,
    /// Opacity of Frame options while the switch changes.
    pub frame_enabled: Option<f32>,
    /// Swatches and options leaving during an 83 ms change, with progress `0.0..=1.0`,
    /// previous bounds, and whether the fade reversed mid-flight (keeping layer order).
    pub frame_previous: Option<Box<(super::FramePanel, f32, Rect, bool)>>,
    /// The pen and highlighter buttons whose ink bar still blends into a new ink: each with
    /// the ink it had and how far the change is, 0.0 to 1.0 (eased).
    pub ink_fades: Vec<(ControlId, [u8; 4], f32)>,
    /// The selection's marks while they move ([`crate::SelectionAnimations`]).
    pub marks: SelectionMotion,
    /// Combined capture mode's or standard mode's standing toolbar morphing into the counting
    /// record bar during a recording hand-off (`view.exiting`).
    pub record_morph: Option<RecordMorph>,
    /// Standing overlay toolbar morphing in place between Quick mark-up and Start bar when
    /// switching Photo <-> Video ([`MORPH`], 250 ms on [`glide`]).
    pub toolbar_morph: Option<StripMorph>,
    /// Opacity (`0.0..=1.0`) of the selection's frame/brackets fading out into the arriving
    /// accent recording border during a recording hand-off (`view.exiting`).
    pub exiting_marks_fade: Option<f32>,
    /// The chevrons still dipping or coming back, and how far down each is, 0.0 to 1.0 of
    /// [`DIP_DIP`] ([`Dips`]); one not listed is down while its button is pressed and up
    /// otherwise.
    pub dips: Vec<(ControlId, f32)>,
}

impl Motion {
    /// Everything in its final state.
    pub const SETTLED: Motion = Motion {
        menu_reveal: None,
        menu_fade: None,
        menu_ghost: None,
        blends: Vec::new(),
        flyout_reveal: None,
        flyout_slide: None,
        flyout_ghost: None,
        toolbar_entrance: None,
        toolbar_ghost: None,
        bar_entrance: None,
        bar_ghost: None,
        bar_away: false,
        tooltip_fade: None,
        tooltip_ghost: None,
        key_tips_fade: None,
        key_tips_ghost: None,
        words_fade: None,
        words_ghost: None,
        chips_fade: Vec::new(),
        chips_ghost: Vec::new(),
        border_flash: None,
        hint_fade: None,
        copy_fades: Vec::new(),
        bar_morph: None,
        glyph_fades: Vec::new(),
        flyout_blends: Vec::new(),
        knobs: Vec::new(),
        flyout_thumb: None,
        flyout_segment: None,
        frame_ratio: None,
        frame_enabled: None,
        frame_previous: None,
        ink_fades: Vec::new(),
        marks: SelectionMotion::SETTLED,
        record_morph: None,
        toolbar_morph: None,
        exiting_marks_fade: None,
        dips: Vec::new(),
    };

    /// A `'static` reference to [`Motion::SETTLED`], for borrowed [`crate::OverlayView::motion`].
    pub fn settled() -> &'static Motion {
        static SETTLED_REF: Motion = Motion::SETTLED;
        &SETTLED_REF
    }

    /// The glyph `id` had and how far its change is, while its glyph cross-fades.
    pub(crate) fn glyph_fade(&self, id: ControlId) -> Option<(ControlId, char, f32)> {
        self.glyph_fades.iter().find(|g| g.0 == id).copied()
    }

    /// How far `id`'s chevron has dipped, 0.0 (up) to 1.0 ([`Motion::dips`]); at rest,
    /// down while its button is `pressed`.
    pub(crate) fn dip(&self, id: ControlId, pressed: bool) -> f32 {
        let rest = if pressed { 1.0 } else { 0.0 };
        self.dips.iter().find(|d| d.0 == id).map_or(rest, |d| d.1)
    }

    /// The blend of `id`, if it is still blending.
    pub(crate) fn blend(&self, id: ControlId) -> Option<&Blend> {
        self.blends.iter().find(|b| b.id == id)
    }

    /// The flyout's blend of `id`, if it is still blending.
    pub(crate) fn flyout_blend(&self, id: ControlId) -> Option<&Blend> {
        self.flyout_blends.iter().find(|b| b.id == id)
    }

    /// How switch `id` looks while it moves.
    pub(crate) fn knob(&self, id: ControlId) -> Option<super::paint::SwitchLook> {
        self.knobs.iter().find(|k| k.0 == id).map(|k| k.1)
    }

    /// The ink button `id`'s bar had and how far its change is, while it blends.
    pub(crate) fn ink_fade(&self, id: ControlId) -> Option<([u8; 4], f32)> {
        self.ink_fades
            .iter()
            .find(|f| f.0 == id)
            .map(|f| (f.1, f.2))
    }

    /// The motion of a flyout that looks as `a` says, opening or closing: its opacity and
    /// its slide each as far as their own curve has taken them.
    pub fn flyout_appearing(a: Appear) -> Motion {
        Motion {
            flyout_reveal: Some(a.opacity),
            flyout_slide: Some(a.slide),
            ..Motion::SETTLED
        }
    }

    /// The open flyout's opacity and slide while it moves ([`Motion::flyout_reveal`],
    /// [`Motion::flyout_slide`]); `None`: in place, fully shown.
    pub(crate) fn flyout_parts(&self) -> Option<(f32, f32)> {
        self.flyout_reveal
            .map(|o| (o, self.flyout_slide.unwrap_or(o)))
    }
}

/// Whether button `id`'s glyph cross-fades into a new one over [`STATE_BLEND`] when it
/// changes: the record bar's system sound and microphone switches, as its Pause does
/// (`RecordBarView`).
fn fades_glyph(id: ControlId) -> bool {
    matches!(id, ControlId::RecSystemSound | ControlId::RecMicrophone)
}

/// The glyph of one button that cross-fades ([`fades_glyph`]) and when it last changed.
#[derive(Debug, Clone, Copy)]
struct Glyph {
    id: ControlId,
    old: char,
    now: char,
    since: Instant,
}

/// The look of one control and when it last changed.
#[derive(Debug, Clone, Copy)]
struct Look {
    id: ControlId,
    from: ControlState,
    to: ControlState,
    since: Instant,
}

fn same_menu(a: &Menu, b: &Menu) -> bool {
    a.button == b.button
}

/// Two flyouts are one that changed when they are of one kind, whatever its settings: a
/// switch turned in the Quick redact flyout, or another shape chosen in the shapes flyout,
/// does not open it again.
pub fn same_flyout(a: &Flyout, b: &Flyout) -> bool {
    std::mem::discriminant(&a.kind) == std::mem::discriminant(&b.kind)
}

impl Appearing<Flyout> {
    /// The caption strip stays in place under its context menu. Animate
    /// just the menu on the way in and out, even on a quick reversal.
    pub fn update_flyout(&mut self, current: Option<&Flyout>, now: Instant) {
        use super::FlyoutKind::{Caption, CaptionMenu};
        let swap = (self.shown.as_ref().map(|f| f.kind), current.map(|f| f.kind));
        self.update(current, now);
        match swap {
            (Some(Caption(_)), Some(CaptionMenu { .. })) => self.ghost = None,
            (Some(CaptionMenu { .. }), Some(Caption(_))) => {
                self.live = Presence::new(self.live.category, self.live.enabled);
                self.live.shown = true;
            }
            _ => {}
        }
    }
}

/// Two strips beside the selection are one that changed unless one is the Start bar and the
/// other is not: Quick markup's toolbar and the Start bar take each other's place as two
/// bars, the old one leaving while the new one enters ([`BAR`]).
fn same_strip(a: &Bar, b: &Bar) -> bool {
    let start = |b: &Bar| b.controls.iter().any(|c| c.id == ControlId::RecStart);
    start(a) == start(b)
}

/// How long the capture bar takes to change between its Photo and Video layouts: its panel
/// closes up or widens, the buttons that stay glide to their places and the switch's raised
/// pill glides to the side chosen, over the motion table's 250 ms on [`glide`], as the
/// thumb of the windows' segmented control slides. The buttons that come and go blend in or
/// out over [`STATE_BLEND`] meanwhile.
pub const MORPH: Duration = Duration::from_millis(table::NORMAL_MS);

/// Whether `b` has the Photo and Video switch.
fn has_switch(b: &Bar) -> bool {
    b.controls
        .iter()
        .any(|c| matches!(c.id, ControlId::Photo | ControlId::Video))
}

/// Whether `a` and `b` are one bar with two layouts of its buttons: the capture bar on its
/// Photo side and on its Video side.
fn relaid(a: &Bar, b: &Bar) -> bool {
    has_switch(a)
        && has_switch(b)
        && !a
            .controls
            .iter()
            .map(|c| c.id)
            .eq(b.controls.iter().map(|c| c.id))
}

/// The capture bar changing between its Photo and Video layouts ([`MORPH`]): the layout it
/// had, and how far the change is.
#[derive(Debug, Clone, PartialEq)]
pub struct Morph {
    /// The bar as it was laid out before.
    pub from: Arc<Bar>,
    /// How far its panel, the buttons that stay and the switch's pill have moved, 0.0 to
    /// 1.0 (eased).
    pub t: f32,
    /// How far the buttons that come or go have blended in or out, 0.0 to 1.0 (eased).
    pub fade: f32,
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
    a + (b - a) * t
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> RectF {
    RectF {
        left: lerp(a.left as f32, b.left as f32, t).round(),
        top: lerp(a.top as f32, b.top as f32, t).round(),
        right: lerp(a.right as f32, b.right as f32, t).round(),
        bottom: lerp(a.bottom as f32, b.bottom as f32, t).round(),
    }
}

/// The checked side of `b`'s switch.
fn checked_side(b: &Bar) -> Option<&Control> {
    b.controls.iter().find(|c| {
        matches!(c.id, ControlId::Photo | ControlId::Video) && c.state == ControlState::Checked
    })
}

impl Morph {
    /// Whether it is the change of `bar` (not of a strip or a ghost painted with it).
    pub(crate) fn of(&self, bar: &Bar) -> bool {
        same_bar(&self.from, bar) && relaid(&self.from, bar)
    }

    /// Where `to`'s panel stands at this moment.
    pub fn panel(&self, to: &Bar) -> RectF {
        lerp_rect(self.from.rect, to.rect, self.t)
    }

    /// Where the button `c` of `to` stands at this moment, when it was on the bar before
    /// too; `None` for one that comes.
    pub fn place(&self, c: &Control) -> Option<Rect> {
        let old = self.from.controls.iter().find(|o| o.id == c.id)?;
        let r = lerp_rect(old.rect, c.rect, self.t);
        Some(Rect {
            left: r.left as i32,
            top: r.top as i32,
            right: r.right as i32,
            bottom: r.bottom as i32,
        })
    }

    /// Where the switch's raised pill stands at this moment: gliding from the side checked
    /// before to the side checked in `to`.
    pub fn pill(&self, to: &Bar) -> Option<RectF> {
        let now = checked_side(to)?;
        let before = checked_side(&self.from).unwrap_or(now);
        Some(lerp_rect(before.rect, now.rect, self.t))
    }
}

/// Two bars are one that changed when their first button is the same (the capture bar
/// stays the capture bar; the picker's bar, which starts with Back, is another).
fn same_bar(a: &Bar, b: &Bar) -> bool {
    a.controls.first().map(|c| c.id) == b.controls.first().map(|c| c.id)
}

/// The running animations of a bar, its menu, its strip and its flyout. Tell it about each
/// change with [`BarAnimations::update`] before painting, then paint
/// [`BarAnimations::motion`].
#[derive(Debug, Clone)]
pub struct BarAnimations {
    enabled: bool,
    /// The bar itself: it enters, and goes when replaced or told ([`BarAnimations::leave`]).
    bar: Appearing<Bar>,
    /// The bar is away for now ([`BarAnimations::set_bar_away`]).
    away: bool,
    /// The bar has been away since it first showed: it comes back with its entrance.
    left: bool,
    /// The bar's open menu.
    menu: Appearing<Menu>,
    /// The open flyout.
    flyout: Appearing<Flyout>,
    /// The Quick markup toolbar.
    toolbar: Appearing<Bar>,
    /// The tooltip.
    tip: Appearing<Tooltip>,
    /// The access keys' tips.
    key_tips: Appearing<KeyTips>,
    /// Scan text's highlights and its QR chips.
    words: Appearing<Highlights>,
    chips: ChipAnimations,
    /// When the selection's outline last began to pulse.
    flashed: Option<Instant>,
    /// When the hint beside the pointer appeared, while it shows.
    hint_shown: Option<Instant>,
    /// When the hint began to fade out, until it has.
    hint_hidden: Option<Instant>,
    /// The hint's opacity curve for DirectComposition, kept in sync with `hint_shown` /
    /// `hint_hidden` so the overlay's hint layer fades without repaints.
    hint_opacity: Option<HintOpacity>,
    looks: Vec<Look>,
    /// Whether `looks` is in the order of the last frame's controls, each id once, so an
    /// unchanged frame can be recognised in one pass ([`BarAnimations::update_looks`]).
    looks_ordered: bool,
    /// The drop-down chevrons' dip while their buttons are pressed.
    dips: Dips,
    /// The bar's copy buttons' glyphs, and the QR chips' ([`BarAnimations::update_chips`]).
    copies: CopyFades,
    chip_copies: CopyFades,
    /// The capture bar's layout before it last changed between Photo and Video, and when
    /// it began to change ([`MORPH`]).
    morph: Option<(Arc<Bar>, Instant)>,
    /// The standing toolbar's layout before it last changed between Quick mark-up and Start
    /// bar, and when it began to morph ([`MORPH`], 250 ms on [`glide`]).
    strip_morph: Option<(Arc<Bar>, Instant)>,
    /// The glyphs that cross-fade when they change ([`fades_glyph`]).
    glyphs: Vec<Glyph>,
    /// The ink bars of the bar's and the toolbar's pen and highlighter.
    inks: Inks,
}

impl BarAnimations {
    /// Whether it animates: Windows' "Animation effects" as given to [`BarAnimations::new`]
    /// or [`BarAnimations::set_enabled`].
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Windows' "Animation effects" turned `on` or off while the bar lives: turned off,
    /// everything that moves is where it was going at once (what goes is gone) and nothing
    /// asks for frames; turned on, nothing replays.
    pub fn set_enabled(&mut self, on: bool) {
        if on == self.enabled {
            return;
        }
        self.enabled = on;
        self.bar.set_enabled(on);
        self.menu.set_enabled(on);
        self.flyout.set_enabled(on);
        self.toolbar.set_enabled(on);
        self.tip.set_enabled(on);
        self.key_tips.set_enabled(on);
        self.words.set_enabled(on);
        self.chips.set_enabled(on);
        self.dips.set_enabled(on);
        self.copies.set_enabled(on);
        self.chip_copies.set_enabled(on);
        self.inks.set_enabled(on);
        if !on {
            self.morph = None;
            self.strip_morph = None;
            self.flashed = None;
            self.hint_hidden = None;
            self.hint_opacity = self.hint_shown.map(HintOpacity::full);
            for l in &mut self.looks {
                l.from = l.to;
            }
            for g in &mut self.glyphs {
                g.old = g.now;
            }
        }
    }

    /// The animations of a bar; `enabled` is Windows' "Animation effects" setting. The bar
    /// enters with its first update.
    pub fn new(enabled: bool) -> BarAnimations {
        BarAnimations {
            enabled,
            bar: Appearing::new(BAR, enabled, same_bar),
            away: false,
            left: false,
            menu: Appearing::new(MENU, enabled, same_menu),
            flyout: Appearing::new(FLYOUT, enabled, same_flyout),
            toolbar: Appearing::new(BAR, enabled, same_strip),
            tip: Appearing::new(TIP, enabled, |_, _| true),
            key_tips: Appearing::new(TIP, enabled, |_, _| true),
            words: Appearing::new(TIP, enabled, Highlights::same_scan),
            chips: ChipAnimations::new(enabled),
            flashed: None,
            hint_shown: None,
            hint_hidden: None,
            hint_opacity: None,
            looks: Vec::new(),
            looks_ordered: false,
            dips: Dips::new(enabled),
            copies: CopyFades::new(enabled),
            chip_copies: CopyFades::new(enabled),
            morph: None,
            strip_morph: None,
            glyphs: Vec::new(),
            inks: Inks::new(enabled),
        }
    }

    /// The capture bar changes at `now` from `old` to `new`, its other layout: it morphs
    /// ([`MORPH`]). Turning back while it still morphs starts from where it got to.
    fn relay(&mut self, old: &Bar, new: &Bar, now: Instant) {
        if !self.enabled {
            return;
        }
        let since = match &self.morph {
            Some((from, since)) if !relaid(from, new) => {
                let elapsed = now.saturating_duration_since(*since);
                if elapsed < MORPH {
                    let reached = progress(elapsed, MORPH, true, glide);
                    let back = MORPH.mul_f32(glide_inverse(1.0 - reached));
                    now.checked_sub(back).unwrap_or(now)
                } else {
                    now
                }
            }
            _ => now,
        };
        self.morph = Some((Arc::new(old.clone()), since));
    }

    /// The morph at `now` ([`BarAnimations::relay`]), while it runs.
    fn morph(&self, now: Instant) -> Option<Morph> {
        let (from, since) = self.morph.as_ref()?;
        let elapsed = now.saturating_duration_since(*since);
        let t = progress(elapsed, MORPH, self.enabled, glide);
        (t < 1.0).then(|| Morph {
            from: Arc::clone(from),
            t,
            fade: progress(elapsed, STATE_BLEND, self.enabled, decelerate),
        })
    }

    /// The standing-toolbar morph at `now`, while it runs (250 ms on [`open`]).
    fn strip_morph(&self, now: Instant) -> Option<StripMorph> {
        let (from, since) = self.strip_morph.as_ref()?;
        let elapsed = now.saturating_duration_since(*since);
        let t = progress(elapsed, MORPH, self.enabled, glide);
        (t < 1.0).then(|| StripMorph {
            from: Arc::clone(from),
            t,
        })
    }

    /// Pulses the selection's outline once, from `now` (again from the start if it was
    /// pulsing).
    pub fn flash(&mut self, now: Instant) {
        self.flashed = Some(now);
    }

    /// The outline pulse at `now`: the glow's strength, `None` once over.
    fn border_flash(&self, now: Instant) -> Option<f32> {
        let since = now.saturating_duration_since(self.flashed?);
        if !self.enabled {
            return (since < PULSE_STILL).then_some(1.0);
        }
        if since < PULSE_IN {
            return Some(progress(since, PULSE_IN, true, decelerate));
        }
        let out = since - PULSE_IN;
        (out < PULSE_OUT).then(|| 1.0 - progress(out, PULSE_OUT, true, decelerate))
    }

    /// A hint appeared beside the pointer at `now`: it fades in ([`HINT_FADE`]). One that
    /// replaces a hint still shown takes its place without a new fade; one that comes back
    /// while the last fades out turns back from the opacity it had got to.
    pub fn show_hint(&mut self, now: Instant) {
        if self.hint_shown.is_none() {
            let left = self.hint_fade(now).unwrap_or(0.0);
            self.hint_shown = Some(back_by(now, left));
            self.hint_opacity = Some(if self.enabled {
                HintOpacity {
                    from: left,
                    to: 1.0,
                    since: now,
                }
            } else {
                HintOpacity::full(now)
            });
        }
        self.hint_hidden = None;
    }

    /// The hint went at `now`: it fades out when `fade`, from the opacity it had got to,
    /// else it is gone at once.
    pub fn hide_hint(&mut self, now: Instant, fade: bool) {
        let opacity = self.hint_fade(now).unwrap_or(1.0);
        let shown = self.hint_shown.take().is_some();
        self.hint_hidden = (shown && fade && self.enabled).then(|| back_by(now, 1.0 - opacity));
        self.hint_opacity = (shown && fade && self.enabled).then_some(HintOpacity {
            from: opacity,
            to: 0.0,
            since: now,
        });
    }

    /// The hint's opacity curve at `now` for a DirectComposition hint layer; `None` once
    /// hidden or after its fade-out has finished.
    pub fn hint_opacity(&self, now: Instant) -> Option<HintOpacity> {
        let o = self.hint_opacity?;
        if o.to <= 0.0 && o.done(now) {
            return None;
        }
        Some(o)
    }

    /// The hint's opacity at `now` while it fades in or out; `None` otherwise.
    fn hint_fade(&self, now: Instant) -> Option<f32> {
        if !self.enabled {
            return None;
        }
        let at = |since: Instant| now.saturating_duration_since(since);
        if let Some(hidden) = self.hint_hidden {
            let t = progress(at(hidden), HINT_FADE, true, linear);
            return (t < 1.0).then_some(1.0 - t);
        }
        let t = progress(at(self.hint_shown?), HINT_FADE, true, linear);
        (t < 1.0).then_some(t)
    }

    /// Whether a flyout is open, as last told ([`BarAnimations::set_flyout`]).
    pub fn flyout_open(&self) -> bool {
        self.flyout.live.shown()
    }

    /// The flyout open at `now`, if any: one that appears opens, one that goes fades out,
    /// one replaced by another kind fades out while the new one opens.
    pub fn set_flyout(&mut self, flyout: Option<&Flyout>, now: Instant) {
        self.flyout.update_flyout(flyout, now);
    }

    /// The Quick markup or Start toolbar shown at `now`, if any: it eases in each time it
    /// appears and fades out when it goes; switching between Quick mark-up and Start bar
    /// while standing morphs the pill in place over [`MORPH`] (250 ms on [`glide`]),
    /// synchronized with the top capture bar's Photo/Video switch.
    pub fn set_toolbar(&mut self, toolbar: Option<&Bar>, now: Instant) {
        if let (Some(old), Some(new)) = (self.toolbar.shown.as_ref(), toolbar)
            && self.toolbar.live.shown()
            && !same_strip(old, new)
        {
            if self.enabled {
                let since = match &self.strip_morph {
                    Some((prev_from, since)) if same_strip(prev_from, new) => {
                        let elapsed = now.saturating_duration_since(*since);
                        if elapsed < MORPH {
                            let reached = progress(elapsed, MORPH, true, glide);
                            let back = MORPH.mul_f32(glide_inverse(1.0 - reached));
                            now.checked_sub(back).unwrap_or(now)
                        } else {
                            now
                        }
                    }
                    _ => now,
                };
                self.strip_morph = Some((Arc::new(old.clone()), since));
            } else {
                self.strip_morph = None;
            }
            self.toolbar.show_at_once(new);
            return;
        }
        if toolbar.is_none() {
            self.strip_morph = None;
        }
        self.toolbar.update(toolbar, now);
    }

    /// The tooltip shown at `now`, if any: it fades in when it appears and out when it goes.
    pub fn set_tooltip(&mut self, tooltip: Option<&Tooltip>, now: Instant) {
        self.tip.update(tooltip, now);
    }

    /// The access keys' tips shown at `now`, if any: they fade in when they appear and out
    /// when they go, as a tooltip.
    pub fn set_key_tips(&mut self, tips: Option<&KeyTips>, now: Instant) {
        self.key_tips.update(tips, now);
    }

    /// Scan text's highlights shown at `now`, if any: they fade in when they appear and out
    /// when they go; a new scan's cross-fade with the old ones.
    pub fn set_words(&mut self, words: Option<&Highlights>, now: Instant) {
        self.words.update(words, now);
    }

    /// The QR chips shown at `now` (none when empty): they fade in when they appear and out
    /// when they go.
    pub fn set_chips(&mut self, chips: Option<&Vec<Chip>>, now: Instant) {
        self.chips.update(chips.map_or(&[], Vec::as_slice), now);
    }

    /// The bar that went and still fades out at `now`, and how far it still is in.
    pub fn bar_ghost(&self, now: Instant) -> Option<(Arc<Bar>, Entrance)> {
        self.bar.ghost(now).map(|(b, a)| (b, a.into()))
    }

    /// Whether a bar shows yet ([`BarAnimations::bar_at_once`], [`BarAnimations::update`]).
    pub fn bar_showing(&self) -> bool {
        self.bar.showing()
    }

    /// `bar` shows from now on without an entrance of its own: it rides its window's
    /// (the overlay's capture bar, on the marks layer rising with the dim).
    pub fn bar_at_once(&mut self, bar: &Bar) {
        self.bar.show_at_once(bar);
    }

    /// Starts `bar`'s entrance as if it began at `since` (typically one compositor refresh
    /// before Frame 1, matching the dim's head start) so the first presented frame already
    /// paints the bar's first visible step instead of a blank 0%-opacity frame.
    pub fn bar_enter_from(&mut self, bar: &Bar, since: Instant) {
        self.bar.update(Some(bar), since);
    }

    /// Whether the main bar is currently playing its entrance animation at `now`.
    pub fn bar_entering(&self, now: Instant) -> bool {
        self.bar.live(now).is_some()
    }

    /// The bar goes away (`away`) at `now`, or comes back: it leaves as a bar leaves (a
    /// fade and a slide up over [`CLOSE`]), gone for input at once, and comes back with its
    /// entrance, from where it got to if it was still fading out (the overlay's capture bar
    /// during a selection drag). Nothing happens while it stays as it was.
    pub fn set_bar_away(&mut self, away: bool, now: Instant) {
        if away == self.away {
            return;
        }
        self.away = away;
        if away {
            self.left = true;
            self.menu.leave(now);
            self.bar.leave(now);
        }
    }

    /// Whether the bar has been away ([`BarAnimations::set_bar_away`]): it never shows at
    /// once again ([`BarAnimations::bar_at_once`]), it enters.
    pub fn bar_left(&self) -> bool {
        self.left
    }

    /// Whether a menu that closed still fades out at `now`.
    pub fn menu_closing(&self, now: Instant) -> bool {
        self.menu
            .ghost
            .as_ref()
            .is_some_and(|(_, p)| p.running(now))
    }

    /// The bar went at `now` (the editor's picker closed): it fades out and slides up.
    pub fn leave(&mut self, now: Instant) {
        self.menu.leave(now);
        self.bar.leave(now);
    }

    /// Starts the animations of what changed in `bar` and `strip` since the last update: the
    /// bar appeared or was replaced, the menu opened or closed, or a button's look changed.
    pub fn update(&mut self, bar: &Bar, strip: Option<&Bar>, now: Instant) {
        // While the bar is away nothing of it shows: it only fades out.
        let shown = (!self.away).then_some(bar);
        if let (Some(old), Some(new)) = (self.bar.shown.as_ref(), shown)
            && same_bar(old, new)
            && relaid(old, new)
        {
            let old = old.clone();
            self.relay(&old, new, now);
        }
        self.bar.update(shown, now);
        self.menu
            .update(shown.filter(|b| b.menu.open).map(|b| &b.menu), now);
        self.copies.update(&bar.controls, now);
        for c in bar.controls.iter().filter(|c| fades_glyph(c.id)) {
            match self.glyphs.iter_mut().find(|g| g.id == c.id) {
                None => self.glyphs.push(Glyph {
                    id: c.id,
                    old: c.icon,
                    now: c.icon,
                    since: now,
                }),
                Some(g) if g.now != c.icon => {
                    *g = Glyph {
                        id: c.id,
                        old: g.now,
                        now: c.icon,
                        since: now,
                    }
                }
                Some(_) => {}
            }
        }
        // Every control's look now, without collecting them: this runs at every frame.
        let current = || {
            let strip = strip
                .into_iter()
                .flat_map(|s| s.controls.iter().map(move |c| (c.id, shown_state(s, c))));
            bar.controls
                .iter()
                .map(|c| (c.id, shown_state(bar, c)))
                .chain(bar.menu.items.iter().map(|i| (i.id, item_state(bar, i))))
                .chain(strip)
        };
        // The chevrons follow the press itself, not an open menu's pressed look.
        let pressed = bar
            .controls
            .iter()
            .chain(strip.into_iter().flat_map(|s| s.controls.iter()))
            .map(|c| (c.id, c.state));
        self.dips.update(pressed, now);
        self.update_looks(current, now);
        let strip_ink = strip.map_or(&[][..], |s| &s.ink[..]);
        self.inks.update(&[&bar.ink, strip_ink], now);
    }

    fn update_looks<I>(&mut self, current: impl Fn() -> I, now: Instant)
    where
        I: Iterator<Item = (ControlId, ControlState)>,
    {
        // During a drag or a blend most frames have the same targets. motion()
        // still advances the blend from the original timestamps.
        if self.looks_ordered && self.looks.iter().map(|l| (l.id, l.to)).eq(current()) {
            return;
        }
        self.looks.retain(|l| current().any(|(id, _)| id == l.id));
        for (id, state) in current() {
            match self.looks.iter_mut().find(|l| l.id == id) {
                None => self.looks.push(Look {
                    id,
                    from: state,
                    to: state,
                    since: now,
                }),
                // A press shows at once; only the way back blends.
                Some(l) if l.to != state && state == ControlState::Pressed => {
                    *l = Look {
                        id,
                        from: state,
                        to: state,
                        since: now,
                    };
                }
                Some(l) if l.to != state => {
                    let elapsed = now.saturating_duration_since(l.since);
                    // Turning back halfway through a blend starts back from where it got
                    // to, so passing over a button does not flash. The curve is not
                    // symmetric, so the time to start back from comes from its inverse.
                    let since = if state == l.from && elapsed < STATE_BLEND {
                        let reached = progress(elapsed, STATE_BLEND, true, decelerate);
                        let back = STATE_BLEND.mul_f32(decelerate_inverse(1.0 - reached));
                        now.checked_sub(back).unwrap_or(now)
                    } else {
                        now
                    };
                    *l = Look {
                        id,
                        from: l.to,
                        to: state,
                        since,
                    };
                }
                Some(_) => {}
            }
        }
        // Put the looks in the controls' order, so the next unchanged frame passes the
        // check above. An id shown twice (two Close buttons) can never pass it: skip the
        // check then, rather than walk the list for nothing at every frame.
        let mut placed = 0;
        let mut ordered = true;
        for (id, _) in current() {
            match self.looks[placed..].iter().position(|l| l.id == id) {
                Some(at) => {
                    self.looks.swap(placed, placed + at);
                    placed += 1;
                }
                None => ordered = false,
            }
        }
        self.looks_ordered = ordered;
    }

    /// Starts the cross-fade of each of `chips`' copy buttons whose check came or went
    /// since the last update ([`Control::copied`]).
    pub fn update_chips(&mut self, chips: &[Chip], now: Instant) {
        self.chip_copies.update_chips(chips, now);
    }

    /// What to paint at `now`.
    pub fn motion(&self, now: Instant) -> Motion {
        let at = |since: Instant, length: Duration, curve: fn(f32) -> f32| {
            progress(
                now.saturating_duration_since(since),
                length,
                self.enabled,
                curve,
            )
        };
        let menu = self.menu.live(now);
        let flyout = self.flyout.live(now);
        let dips = self.dips.shown(now);
        let blends = self
            .looks
            .iter()
            .filter(|l| l.from != l.to)
            .map(|l| Blend {
                id: l.id,
                from: l.from,
                t: at(l.since, STATE_BLEND, decelerate),
            })
            .filter(|b| b.t < 1.0)
            .collect();
        Motion {
            menu_reveal: menu.map(|a| a.reveal).filter(|r| *r < 1.0),
            menu_fade: menu.map(|a| a.opacity).filter(|o| *o < 1.0),
            menu_ghost: self.menu.ghost(now),
            blends,
            flyout_reveal: flyout.map(|a| a.opacity),
            flyout_slide: flyout.map(|a| a.slide),
            flyout_ghost: self.flyout.ghost(now),
            toolbar_entrance: self.toolbar.live(now).map(Entrance::from),
            toolbar_ghost: self.toolbar.ghost(now).map(|(b, a)| (b, a.into())),
            bar_entrance: self.bar.live(now).map(Entrance::from),
            bar_ghost: self.bar.ghost(now).map(|(b, a)| (b, a.into())),
            bar_away: self.away,
            tooltip_fade: self.tip.live(now).map(|a| a.opacity),
            tooltip_ghost: self.tip.ghost(now).map(|(t, a)| (t, a.opacity)),
            key_tips_fade: self.key_tips.live(now).map(|a| a.opacity),
            key_tips_ghost: self.key_tips.ghost(now).map(|(t, a)| (t, a.opacity)),
            words_fade: self.words.live(now).map(|a| a.opacity),
            words_ghost: self.words.ghost(now).map(|(w, a)| (w, a.opacity)),
            chips_fade: self
                .chips
                .slots
                .iter()
                .filter_map(|s| Some((s.shown.as_ref()?.copy.id, s.live(now)?.opacity)))
                .collect(),
            chips_ghost: self.chips.ghosts(now).collect(),
            border_flash: self.border_flash(now),
            hint_fade: self.hint_fade(now),
            copy_fades: [&self.copies, &self.chip_copies]
                .into_iter()
                .flat_map(|c| c.fades(now))
                .collect(),
            bar_morph: self.morph(now),
            glyph_fades: self
                .glyphs
                .iter()
                .filter(|g| g.old != g.now)
                .map(|g| (g.id, g.old, at(g.since, STATE_BLEND, decelerate)))
                .filter(|g| g.2 < 1.0)
                .collect(),
            // The flyout's own looks are the window's ([`crate::FlyoutLooks`]).
            flyout_blends: Vec::new(),
            knobs: Vec::new(),
            flyout_thumb: None,
            flyout_segment: None,
            frame_ratio: None,
            frame_enabled: None,
            frame_previous: None,
            ink_fades: self.inks.fades(now),
            marks: SelectionMotion::SETTLED,
            record_morph: None,
            toolbar_morph: self.strip_morph(now),
            exiting_marks_fade: None,
            dips,
        }
    }

    /// Whether anything still moves at `now`: keep painting until it is false. The same as
    /// [`BarAnimations::motion`] differing from [`Motion::SETTLED`], without making it.
    pub fn running(&self, now: Instant) -> bool {
        self.hint_fade(now).is_some() || self.running_without_hint(now)
    }

    /// Like [`BarAnimations::running`], excluding the hint fade when DirectComposition
    /// animates the hint layer's opacity without frame repaints.
    pub fn running_without_hint(&self, now: Instant) -> bool {
        self.border_flash(now).is_some()
            || self.morph(now).is_some()
            || self.strip_morph(now).is_some()
            || self.glyphs.iter().any(|g| {
                g.old != g.now
                    && progress(
                        now.saturating_duration_since(g.since),
                        STATE_BLEND,
                        self.enabled,
                        decelerate,
                    ) < 1.0
            })
            || self.copies.running(now)
            || self.chip_copies.running(now)
            || self.bar.running(now)
            || self.menu.running(now)
            || self.flyout.running(now)
            || self.toolbar.running(now)
            || self.tip.running(now)
            || self.key_tips.running(now)
            || self.words.running(now)
            || self.chips.running(now)
            || self.inks.running(now)
            || self.dips.running(now)
            || self.looks.iter().any(|l| {
                l.from != l.to
                    && progress(
                        now.saturating_duration_since(l.since),
                        STATE_BLEND,
                        self.enabled,
                        decelerate,
                    ) < 1.0
            })
    }
}

#[cfg(test)]
mod tests {
    use snip_geometry::{Mode, Monitor, MonitorId, Point, Rect};

    use super::super::{TextMenuKind, capture_bar, color_picker_bar, text_menu};
    use super::*;

    fn bar() -> Bar {
        capture_bar(&monitor(), Mode::Rectangle, false, false, false, false)
    }

    fn picker_bar() -> Bar {
        color_picker_bar(
            &monitor(),
            [1, 2, 3, 0xff],
            super::super::ColorFormat::Hex,
            true,
        )
    }

    /// Animations that have shown `bar` since a second before `now`: its entrance is over.
    fn settled(bar: &Bar, now: Instant) -> BarAnimations {
        let mut a = BarAnimations::new(true);
        a.update(bar, None, now - Duration::from_secs(1));
        a
    }

    fn a_flyout() -> Flyout {
        text_menu(
            TextMenuKind::Word,
            Point { x: 100, y: 100 },
            monitor().bounds,
            100,
        )
    }

    /// What moves as it comes or goes fades evenly over 83 ms while its slide keeps its own
    /// time; what only fades takes 167 ms; frame by frame at 60 and 240 Hz.
    #[test]
    fn what_moves_fades_over_83_ms_and_what_only_fades_keeps_167() {
        let ms = |d: Duration| d.as_secs_f32() * 1000.0;
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            let t0 = Instant::now();
            // A flyout: its fade linear over 83 ms both ways, its slide still over 167 ms.
            let mut p = Presence::new(FLYOUT, true);
            p.set(true, t0);
            for n in 0..=(hz as u32 / 6 + 1) {
                let e = frame * n;
                let a = p.at(t0 + e).unwrap_or(Appear::IN);
                let fade = (ms(e) / 83.0).min(1.0);
                assert!((a.opacity - fade).abs() < 1e-3, "{hz} Hz in {n}: {a:?}");
                if e < FLYOUT_OPEN {
                    assert!(a.slide < 1.0 + FLYOUT.land, "{hz} Hz in {n}: {a:?}");
                }
            }
            let out = t0 + Duration::from_secs(1);
            p.set(false, out);
            for n in 1..hz as u32 / 4 {
                let e = frame * n;
                match p.at(out + e) {
                    Some(a) => {
                        assert!((a.opacity - (1.0 - ms(e) / 83.0)).abs() < 1e-3, "{a:?}")
                    }
                    None => assert!(e >= Duration::from_millis(83), "{hz} Hz: gone early"),
                }
            }
            assert_eq!(
                p.at(out + Duration::from_millis(83)),
                None,
                "{hz} Hz: frames after"
            );
            // What only fades out (the mode menu, the loupe, a tooltip), and the lens, whose
            // opacity is its size: evenly over 167 ms.
            for (name, c) in [
                ("menu", MENU),
                ("loupe", LOUPE),
                ("tip", TIP),
                ("lens", LENS),
            ] {
                let mut l = Presence::shown_at_once(c, true);
                l.set(false, out);
                for n in 0..=hz as u32 / 6 {
                    let e = frame * n;
                    let o = l.at(out + e).map_or(0.0, |a| a.opacity);
                    let want = (1.0 - ms(e) / 167.0).max(0.0);
                    assert!((o - want).abs() < 1e-3, "{name}, {hz} Hz {n}: {o}");
                }
                assert!(!l.running(out + Duration::from_millis(167)), "{name}");
            }
        }
    }

    /// A content dialog follows WinUI's ContentDialog frame by frame at 60 and 240 Hz:
    /// opacity linear over 83 ms each way; its scale settles from 1.05 over 250 ms and grows
    /// back over 167 ms, both on (0, 0, 0, 1); once faded out it asks for no more frames.
    /// Turned back half-way, every part goes on from what was shown.
    #[test]
    fn a_dialog_scales_and_fades_like_winui_s_content_dialog() {
        let ms = |d: Duration| d.as_secs_f32() * 1000.0;
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            let t0 = Instant::now();
            let mut p = Presence::new(DIALOG, true);
            p.set(true, t0);
            for n in 0..=(hz as u32 / 4 + 1) {
                let e = frame * n;
                let a = p.at(t0 + e).unwrap_or(Appear::IN);
                let fade = (ms(e) / 83.0).min(1.0);
                let scale = if e >= DIALOG_SCALE_IN {
                    1.0
                } else {
                    decelerate(ms(e) / 250.0)
                };
                assert!((a.opacity - fade).abs() < 1e-3, "{hz} Hz in {n}: {a:?}");
                assert!((a.slide - scale).abs() < 1e-3, "{hz} Hz in {n}: {a:?}");
            }
            assert_eq!(p.at(t0 + DIALOG_SCALE_IN), None, "{hz} Hz: shown");
            let out = t0 + Duration::from_secs(1);
            p.set(false, out);
            for n in 1..hz as u32 / 8 {
                let e = frame * n;
                match p.at(out + e) {
                    Some(a) => {
                        assert!((a.opacity - (1.0 - ms(e) / 83.0)).abs() < 1e-3, "{a:?}");
                        let grow = decelerate(ms(e) / 167.0);
                        assert!((a.slide - (1.0 - grow)).abs() < 1e-3, "{hz} Hz out {n}");
                    }
                    None => assert!(e >= DIALOG_FADE, "{hz} Hz: gone at frame {n}"),
                }
            }
            assert_eq!(
                p.at(out + DIALOG_FADE),
                None,
                "{hz} Hz: no frames once faded"
            );
            // Turned back half-way through its showing, from what was shown.
            let mut q = Presence::new(DIALOG, true);
            q.set(true, t0);
            let turn = t0 + frame * (hz as u32 / 24).max(1);
            let before = q.at(turn).unwrap();
            q.set(false, turn);
            let after = q.at(turn).unwrap();
            assert!(
                (before.opacity - after.opacity).abs() < 1e-4,
                "{before:?} {after:?}"
            );
            assert!(
                (before.slide - after.slide).abs() < 1e-4,
                "{before:?} {after:?}"
            );
        }
    }

    /// Every flyout lands one way: drawn on whole pixels ([`super::super::flyout_offset`]),
    /// at 240 Hz the refreshes at which it shows somewhere new come at most two apart at the
    /// end, and it is in place within 12 refreshes (eased all the way in, the last came 9
    /// after the one before at 150 %); at 60 Hz it is in place by the third frame.
    #[test]
    fn a_flyout_lands_on_whole_pixels_without_a_late_last_step() {
        use super::super::flyout_offset;
        for scale in [100, 125, 150, 200, 250] {
            let f = Flyout {
                scale_percent: scale,
                ..a_flyout()
            };
            for (hz, within) in [(240u64, 12u32), (60, 3)] {
                let frame = Duration::from_nanos(1_000_000_000 / hz);
                let t0 = Instant::now();
                let mut a = Appearing::new(FLYOUT, true, same_flyout);
                a.update(Some(&f), t0);
                let mut shown = None;
                let mut steps = Vec::new();
                for n in 0..60u32 {
                    let slide = a.live(t0 + frame * n).map_or(1.0, |x| x.slide);
                    let dy = flyout_offset(&f, slide);
                    assert_eq!(dy, dy.round(), "{scale} % {hz} Hz: {dy} is not whole");
                    if shown != Some(dy) {
                        steps.push(n);
                        shown = Some(dy);
                    }
                }
                let gaps: Vec<u32> = steps.windows(2).map(|w| w[1] - w[0]).collect();
                assert!(
                    steps.last().is_some_and(|n| *n <= within)
                        && (hz == 60 || gaps.iter().rev().take(2).all(|g| *g <= 2)),
                    "{scale} % {hz} Hz: steps at {steps:?}"
                );
            }
        }
    }

    /// "Animation effects" turned off while a bar enters, its flyout opens, its menu fades
    /// out and a button blends: everything is at its end on the next frame and nothing
    /// asks for frames, at 60 and 240 Hz; turned on again, nothing replays.
    #[test]
    fn animation_effects_turned_off_mid_motion_land_at_once() {
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            let t0 = Instant::now();
            let mut a = BarAnimations::new(true);
            let mut b = bar();
            b.menu.open = true;
            a.update(&b, None, t0);
            a.set_flyout(Some(&a_flyout()), t0);
            b.menu.open = false;
            if let Some(c) = b.controls.first_mut() {
                c.state = ControlState::Hovered;
            }
            let mid = t0 + frame * 2;
            a.update(&b, None, mid);
            assert!(a.running(mid + frame), "{hz} Hz: moving before");
            a.set_enabled(false);
            let next = mid + frame;
            assert!(!a.running(next), "{hz} Hz: still moving with effects off");
            let m = a.motion(next);
            assert_eq!(
                (
                    m.bar_entrance,
                    m.flyout_reveal,
                    m.menu_ghost.is_some(),
                    m.blends.len()
                ),
                (None, None, false, 0),
                "{hz} Hz"
            );
            a.set_enabled(true);
            for n in 1..=hz as u32 / 4 {
                assert!(
                    !a.running(next + frame * n),
                    "{hz} Hz: replays when turned on, frame {n}"
                );
            }
            // A chevron half-way down, and a flyout's switch turned under the pointer.
            let mut dips = Dips::new(true);
            dips.update(
                [(ControlId::ModeMenu, ControlState::Pressed)].into_iter(),
                t0,
            );
            assert!(dips.running(mid), "{hz} Hz: a dip moving before");
            dips.set_enabled(false);
            dips.set_enabled(true);
            assert!(!dips.running(mid), "{hz} Hz: the dip replays");
            let mut switch = crate::SwitchMotion::new(false);
            switch.set(true, true, false, t0, true);
            assert!(switch.running(mid, true), "{hz} Hz: a switch moving before");
            switch.settle();
            assert!(!switch.running(mid, true), "{hz} Hz: the switch replays");
        }
    }

    #[test]
    fn a_bar_changing_shape_glides_on_windows_point_to_point_curve() {
        // Windows 11's point-to-point curve, cubic-bezier(0.55, 0.55, 0, 1), over the same
        // 250 ms: frame by frame at 60 and 240 Hz, under way in the first frame, never
        // backwards, in place exactly at the end and not before.
        let point = |t: f32| cubic_bezier(0.55, 0.55, 0.0, 1.0, t);
        assert_eq!(MORPH, Duration::from_millis(250));
        for hz in [60.0_f32, 240.0] {
            // The markup toolbar into the record bar, over its own 220 ms.
            for n in 0..=(hz / 4.0) as u32 {
                let ms = n as f32 * 1000.0 / hz;
                let (v, want) = (record_morph_share(ms), point((ms / 220.0).min(1.0)));
                assert!(
                    (v - want).abs() < 1e-4,
                    "{hz} Hz frame {n}: {v}, not {want}"
                );
            }
            let frame = 1.0 / hz;
            let mut last = 0.0;
            let mut n = 1;
            loop {
                let elapsed = Duration::from_secs_f32(frame * n as f32);
                let v = progress(elapsed, MORPH, true, glide);
                let want = point((elapsed.as_secs_f32() / 0.25).min(1.0));
                assert!(
                    (v - want).abs() < 1e-4,
                    "{hz} Hz frame {n}: {v} against {want}"
                );
                assert!(v >= last, "{hz} Hz frame {n} went back: {v} < {last}");
                if n == 1 {
                    assert!(v > 0.0, "{hz} Hz: no movement in the first frame");
                }
                if elapsed + Duration::from_millis(1) < MORPH {
                    assert!(v < 1.0, "{hz} Hz: in place early at frame {n}");
                } else if elapsed >= MORPH {
                    assert_eq!(v, 1.0, "{hz} Hz: not in place at the end");
                    break;
                }
                last = v;
                n += 1;
            }
            // A turn mid-way goes back from where it got to, on the same curve.
            let reached = progress(MORPH / 2, MORPH, true, glide);
            let back = MORPH.mul_f32(glide_inverse(1.0 - reached));
            assert!((progress(back, MORPH, true, glide) - (1.0 - reached)).abs() < 1e-3);
        }
        // Without "Animation effects": in place at once.
        assert_eq!(progress(Duration::ZERO, MORPH, false, glide), 1.0);
    }

    /// A part already where it goes asks for no frames: a bar told to go and to come back
    /// at the same moment is in place, and settles at once instead of running its 367 ms
    /// slide over no distance. At 60 and 240 Hz, no frame of it is still running.
    #[test]
    fn a_part_with_no_way_to_go_asks_for_no_frames() {
        for hz in [60u64, 240] {
            let frame = Duration::from_nanos(1_000_000_000 / hz);
            let t0 = Instant::now();
            let mut p = Presence::shown_at_once(BAR, true);
            p.set(false, t0);
            p.set(true, t0);
            for n in 0..30u32 {
                let at = t0 + frame * n;
                assert_eq!(p.at(at), None, "{hz} Hz frame {n}: still moving");
            }
            // A part with a way to go still runs its full span.
            let mut q = Presence::new(FLYOUT, true);
            q.set(true, t0);
            assert!(q.running(t0 + frame), "{hz} Hz: a real opening runs");
        }
    }

    #[track_caller]
    fn check_visits(a: &mut BarAnimations, b: &Bar, at: Instant) {
        let visits = std::cell::Cell::new(0);
        let current = || {
            b.controls
                .iter()
                .map(|c| (c.id, shown_state(b, c)))
                .chain(b.menu.items.iter().map(|i| (i.id, item_state(b, i))))
                .inspect(|_| visits.set(visits.get() + 1))
        };
        a.update_looks(current, at);
        assert_eq!(visits.get(), b.controls.len() + b.menu.items.len());
    }

    #[test]
    fn an_unchanged_bar_visits_each_control_once_while_hover_blends() {
        let now = Instant::now();
        let mut b = bar();
        let mut a = settled(&b, now);
        b.controls[0].state = ControlState::Hovered;
        a.update(&b, None, now);
        let next = now + Duration::from_millis(10);
        check_visits(&mut a, &b, next);
        assert!(a.motion(next).blend(b.controls[0].id).is_some());

        // A control that leaves and comes back in the middle keeps the fast path.
        let gone = b.controls.remove(1);
        a.update(&b, None, next);
        b.controls.insert(1, gone);
        a.update(&b, None, next);
        check_visits(&mut a, &b, next + Duration::from_millis(10));
    }

    #[test]
    fn changing_controls_reuses_the_buffers_and_leaves_the_latest_ghost() {
        let now = Instant::now();
        let mut b = bar();
        let mut a = settled(&b, now);
        let buffers = |b: &Bar| (b.controls.as_ptr(), b.menu.items.as_ptr());
        let before = buffers(a.bar.shown.as_ref().unwrap());
        b.controls[0].state = ControlState::Hovered;
        b.menu.open = true;
        b.menu.highlight = Some(b.menu.items[0].id);
        a.update(&b, None, now);
        assert_eq!(buffers(a.bar.shown.as_ref().unwrap()), before);
        a.bar.leave(now);
        assert_eq!(*a.bar.ghost(now).unwrap().0, b);

        let mut f = a_flyout();
        a.set_flyout(Some(&f), now);
        let before = a.flyout.shown.as_ref().unwrap().controls.as_ptr();
        f.controls[0].state = ControlState::Hovered;
        a.set_flyout(Some(&f), now);
        let shown = a.flyout.shown.as_ref().unwrap();
        assert_eq!(shown.controls.as_ptr(), before);
        assert_eq!(*shown, f);
    }

    fn monitor() -> Monitor {
        Monitor {
            id: MonitorId(1),
            bounds: Rect {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
            scale_percent: 100,
            hdr: false,
        }
    }

    fn rect_of(bar: &Bar, id: ControlId) -> Option<Rect> {
        bar.controls.iter().find(|c| c.id == id).map(|c| c.rect)
    }

    #[test]
    fn the_capture_bar_morphs_between_its_photo_and_video_layouts() {
        let now = Instant::now();
        let photo = capture_bar(&monitor(), Mode::Rectangle, false, true, false, false);
        let video = capture_bar(&monitor(), Mode::Rectangle, false, true, true, false);
        assert!(video.rect.width() < photo.rect.width());
        let mut a = settled(&photo, now);
        a.update(&video, None, now);
        let at = |ms: u64| a.motion(now + Duration::from_millis(ms)).bar_morph;
        // It starts from the Photo layout, the pill on Photo...
        let start = at(0).unwrap();
        assert_eq!(start.panel(&video), RectF::from(photo.rect));
        let photo_side = rect_of(&photo, ControlId::Photo).map(RectF::from);
        assert_eq!(start.pill(&video), photo_side);
        // ...is most of the way there halfway (open), both still moving...
        let half = at(MORPH.as_millis() as u64 / 2).unwrap();
        let w = half.panel(&video).right - half.panel(&video).left;
        assert!(
            w < photo.rect.width() as f32 && w > video.rect.width() as f32,
            "{w}"
        );
        let pill = half.pill(&video).unwrap();
        let (from, to) = (
            photo_side.unwrap(),
            RectF::from(rect_of(&video, ControlId::Video).unwrap()),
        );
        assert!(pill.left > from.left && pill.left < to.left, "{pill:?}");
        assert_eq!(pill.right - pill.left, to.right - to.left);
        // ...Close glides, the buttons that go fade out over 83 ms...
        let close = half.place(video.controls.last().unwrap()).unwrap();
        assert!(close.left > video.controls.last().unwrap().rect.left);
        let photo_now = video
            .controls
            .iter()
            .find(|c| c.id == ControlId::Photo)
            .unwrap();
        let glided = half.place(photo_now).unwrap();
        assert!(glided.left < photo_now.rect.left && glided.left > from.left as i32 - 1);
        assert!(at(41).is_some_and(|m| m.fade > 0.5 && m.fade < 1.0));
        assert!(at(83).is_some_and(|m| m.fade == 1.0));
        // ...and is over after 250 ms.
        assert!(a.running(now + MORPH - Duration::from_millis(1)));
        assert_eq!(at(MORPH.as_millis() as u64), None);
        assert!(!a.running(now + MORPH));
        // Back to Photo halfway: from where it got to, no jump.
        let back = now + MORPH / 2;
        let was = a.motion(back).bar_morph.unwrap().panel(&video);
        a.update(&photo, None, back);
        let m = a.motion(back).bar_morph.unwrap();
        let is = m.panel(&photo);
        assert!((is.left - was.left).abs() <= 1.0 && (is.right - was.right).abs() <= 1.0);
        // No morph with Windows' "Animation effects" off, nor for a change of look only.
        let mut off = BarAnimations::new(false);
        off.update(&photo, None, now);
        off.update(&video, None, now);
        assert_eq!(off.motion(now).bar_morph, None);
        let mut hovered = video.clone();
        hovered.controls[0].state = ControlState::Hovered;
        let mut b = settled(&video, now);
        b.update(&hovered, None, now);
        assert_eq!(b.motion(now).bar_morph, None);
    }

    #[test]
    fn quick_markup_s_toolbar_and_the_start_bar_take_each_other_s_place() {
        let toolbar = super::super::markup_toolbar(
            super::super::ToolbarKind::Overlay,
            100,
            snip_draw::Tool::Select,
            &snip_draw::default_style(),
            false,
            false,
            super::super::TextTools::Hidden,
            super::super::RecordAction::Hidden,
        );
        let selection = Rect {
            left: 100,
            top: 100,
            right: 400,
            bottom: 300,
        };
        let start = super::super::start_bar(
            selection,
            monitor().bounds,
            100,
            &super::super::StartBarState {
                size: selection.size(),
                system_sound: true,
                mic: super::super::RecMic::Off,
            },
        );
        assert_eq!(toolbar.controls[0].id, ControlId::Select);
        assert!(!same_strip(&toolbar, &start));
        assert!(same_strip(&start, &start.translate(10, 0)));
        assert!(same_strip(&toolbar, &toolbar));
        // Switching Photo <-> Video on a standing selection morphs the pill in place over
        // MORPH (250 ms on glide()), synchronized with the top capture bar's relay, with no
        // ghost or entrance slide, and reverses mid-flight without a jump.
        let now = Instant::now();
        let photo_bar =
            super::super::capture_bar(&monitor(), Mode::Rectangle, true, true, false, false);
        let video_bar =
            super::super::capture_bar(&monitor(), Mode::Rectangle, true, true, true, false);
        let mut a = settled(&photo_bar, now);
        a.set_toolbar(Some(&toolbar), now - Duration::from_secs(1));
        a.set_toolbar(Some(&start), now);
        a.update(&video_bar, Some(&start), now);
        let m = a.motion(now);
        assert!(m.toolbar_ghost.is_none());
        assert!(m.toolbar_entrance.is_none());
        let morph = m.toolbar_morph.expect("standing strip morph");
        assert_eq!(morph.from.rect, toolbar.rect);
        assert_eq!(morph.t, 0.0);
        assert!(a.running(now + Duration::from_millis(100)));

        // Mid-flight progress matches the capture bar's glide() curve identically and reverses cleanly.
        let mid_t = now + Duration::from_millis(100);
        let m_mid = a.motion(mid_t);
        let bar_mid = m_mid.bar_morph.expect("top capture bar morph");
        let mid = m_mid.toolbar_morph.expect("mid-flight strip morph");
        assert_eq!(
            mid.t, bar_mid.t,
            "standing pill and capture bar must share the exact 250 ms glide() curve"
        );
        let panel_before = mid.panel(&start);
        a.set_toolbar(Some(&toolbar), mid_t);
        let rev = a.motion(mid_t).toolbar_morph.expect("reversed morph");
        assert_eq!(rev.from.rect, start.rect);
        assert_eq!(
            rev.panel(&toolbar),
            panel_before,
            "mid-flight reversal must preserve panel rect"
        );
        assert!(
            a.motion(mid_t + MORPH).toolbar_morph.is_none(),
            "morph finishes within MORPH (250 ms)"
        );
    }

    #[test]
    fn the_sound_switches_glyphs_cross_fade_over_83_ms() {
        use super::super::{RecMic, RecordBarState, record_bar};
        let zone = Rect {
            left: 100,
            top: 100,
            right: 700,
            bottom: 400,
        };
        let state = |system_sound, mic| RecordBarState {
            paused: false,
            elapsed_ms: 0,
            system_sound,
            mic,
        };
        let bar = |s: RecordBarState| record_bar(zone, monitor().bounds, 100, &s);
        let glyph = |b: &Bar, id| b.controls.iter().find(|c| c.id == id).map(|c| c.icon);
        let (on, muted) = (bar(state(true, RecMic::Off)), bar(state(false, RecMic::On)));
        let now = Instant::now();
        let mut a = BarAnimations::new(true);
        a.update(&on, None, now - Duration::from_secs(1));
        a.update(&muted, None, now);
        let at = |ms: u64| a.motion(now + Duration::from_millis(ms)).glyph_fades;
        // Both changed: each fades from its old glyph, quickly first (decelerate).
        let start = at(0);
        let sound = ControlId::RecSystemSound;
        let mic = ControlId::RecMicrophone;
        assert_eq!(
            start,
            vec![
                (sound, glyph(&on, sound).unwrap(), 0.0),
                (mic, glyph(&on, mic).unwrap(), 0.0)
            ]
        );
        assert!(
            at(20).iter().all(|g| g.2 > 0.5 && g.2 < 1.0),
            "{:?}",
            at(20)
        );
        assert!(a.running(now + Duration::from_millis(82)));
        assert_eq!(at(83), vec![]);
        assert!(!a.running(now + Duration::from_millis(83)));
        // None with Windows' "Animation effects" off.
        let mut off = BarAnimations::new(false);
        off.update(&on, None, now);
        off.update(&muted, None, now);
        assert_eq!(off.motion(now).glyph_fades, vec![]);
    }

    #[test]
    fn pure_curves_start_and_settle() {
        let length = MENU_OPEN;
        for curve in [decelerate as fn(f32) -> f32, snipping_reveal] {
            assert_eq!(progress(Duration::ZERO, length, true, curve), 0.0);
            assert_eq!(progress(length, length, true, curve), 1.0);
            assert_eq!(progress(length * 2, length, true, curve), 1.0);
            assert_eq!(progress(Duration::ZERO, length, false, curve), 1.0);
        }
        // Halfway, an opening is mostly done.
        assert!(progress(length / 2, length, true, snipping_reveal) > 0.85);
    }

    #[test]
    fn the_bar_enters_with_its_first_frame_as_a_popup() {
        // Every element that appears animates: the bar fades in over 83 ms and slides down
        // on Windows' popup curve, landing on whole pixels within the fade, usable from the
        // first frame.
        let now = Instant::now();
        let mut a = BarAnimations::new(true);
        a.update(&bar(), None, now);
        let at = |ms: u64| a.motion(now + Duration::from_millis(ms)).bar_entrance;
        assert_eq!(
            at(0),
            Some(Entrance {
                opacity: 0.0,
                slide: 0.0
            })
        );
        assert!(at(20).is_some_and(|e| e.slide > 0.6 && e.slide < 1.0));
        assert!(at(41).is_some_and(|e| (e.opacity - 41.0 / 83.0).abs() < 0.01));
        // In place and opaque at 83 ms: nothing is left to paint, though the curve runs on.
        assert!(at(82).is_some_and(|e| e.slide == 1.0));
        assert!(a.running(now + Duration::from_millis(82)));
        assert_eq!(a.motion(now + Duration::from_millis(83)), Motion::SETTLED);
        assert!(!a.running(now + Duration::from_millis(83)));
    }

    #[test]
    fn bar_enter_from_begins_one_refresh_earlier_on_the_same_curve() {
        let now = Instant::now();
        let frame = Duration::from_nanos(1_000_000_000 / 240);
        let b = picker_bar();
        let mut a = BarAnimations::new(true);
        let since = now - frame;
        a.bar_enter_from(&b, since);
        // Subsequent `update` at `now` keeps `since` intact.
        a.update(&b, None, now);
        let first = a
            .motion(now)
            .bar_entrance
            .expect("still entering on Frame 1");
        assert!(first.opacity > 0.04 && first.opacity < 0.06, "{first:?}");
        assert!(first.slide > 0.1 && first.slide < 0.25, "{first:?}");
        assert!(a.bar_entering(now));
        // Matches a normal entrance started at `since` at every sample.
        let mut normal = BarAnimations::new(true);
        normal.update(&b, None, since);
        for ms in [0u64, 4, 20, 41, 78, 83] {
            let t = now + Duration::from_millis(ms);
            assert_eq!(a.motion(t).bar_entrance, normal.motion(t).bar_entrance);
        }
        assert!(!a.bar_entering(now + Duration::from_millis(83)));

        // Animations off still settles immediately.
        let mut off = BarAnimations::new(false);
        off.bar_enter_from(&b, since);
        assert_eq!(off.motion(now).bar_entrance, None);
        assert!(!off.bar_entering(now));
    }

    #[test]
    fn the_bar_lands_on_whole_pixels_without_a_late_last_step() {
        // The refreshes (240 Hz) at which the bar, drawn on whole pixels, shows somewhere
        // new: its last two steps come at most two refreshes apart, at any scale.
        let frame = Duration::from_nanos(1_000_000_000 / 240);
        for scale in [100, 125, 150, 200, 250] {
            let mut b = bar();
            b.scale_percent = scale;
            let px = snip_geometry::dip_to_px(TOOLBAR_SLIDE_DIP, scale) as f32;
            let now = Instant::now();
            let mut a = BarAnimations::new(true);
            a.update(&b, None, now);
            let mut shown = None;
            let mut steps = Vec::new();
            for n in 0..100u32 {
                let e = a.motion(now + frame * n).bar_entrance;
                let dy = e.map_or(0.0, |e| ((1.0 - e.slide) * px).round());
                if shown != Some(dy) {
                    steps.push(n);
                    shown = Some(dy);
                }
            }
            let gaps: Vec<u32> = steps.windows(2).map(|w| w[1] - w[0]).collect();
            assert!(
                gaps.len() >= 2 && gaps[gaps.len() - 2..].iter().all(|g| *g <= 2),
                "{scale} %: steps at {steps:?}"
            );
        }
    }

    #[test]
    fn a_bar_replaced_by_another_leaves_while_the_new_one_enters() {
        // The overlay's capture bar and the colour picker's bar change places.
        let now = Instant::now();
        let capture = bar();
        let mut a = settled(&capture, now);
        let picker = picker_bar();
        a.update(&picker, None, now);
        let m = a.motion(now);
        assert_eq!(
            m.bar_entrance,
            Some(Entrance {
                opacity: 0.0,
                slide: 0.0
            })
        );
        let ghost = m.bar_ghost.as_ref().map(|(b, e)| (b.rect, *e));
        assert_eq!(
            ghost,
            Some((
                capture.rect,
                Entrance {
                    opacity: 1.0,
                    slide: 1.0
                }
            ))
        );
        // It fades out evenly over 83 ms while it slides back up on the accelerate curve,
        // slow first; faded out, it is gone.
        let half = a.motion(now + MOVING_FADE / 2).bar_ghost.map(|(_, e)| e);
        assert!(
            half.is_some_and(|e| (e.opacity - 0.5).abs() < 0.01 && e.slide > 0.9 && e.slide < 1.0),
            "{half:?}"
        );
        assert_eq!(a.motion(now + MOVING_FADE).bar_ghost, None);
        // Back to the capture bar halfway through its fade: it comes back from where it got
        // to, while the picker's bar goes from where it is.
        let back = now + MOVING_FADE / 2;
        let picker_then = a.motion(back).bar_entrance;
        a.update(&capture, None, back);
        let m = a.motion(back);
        assert_eq!(m.bar_entrance, half);
        assert_eq!(
            m.bar_ghost.map(|(b, e)| (b.rect, Some(e))),
            Some((picker.rect, picker_then.or(Some(Appear::IN.into()))))
        );
    }

    #[test]
    fn the_editor_s_bar_leaves_when_told() {
        let now = Instant::now();
        let b = bar();
        let mut a = settled(&b, now);
        a.leave(now);
        assert_eq!(
            a.bar_ghost(now).map(|(_, e)| e),
            Some(Entrance {
                opacity: 1.0,
                slide: 1.0
            })
        );
        assert!(a.running(now + MOVING_FADE - Duration::from_millis(1)));
        assert!(a.bar_ghost(now + MOVING_FADE).is_none());
        assert!(!a.running(now + MOVING_FADE));
        // Gone at once with Windows' "Animation effects" off.
        let mut off = BarAnimations::new(false);
        off.update(&b, None, now);
        off.leave(now);
        assert!(off.bar_ghost(now).is_none());
        assert!(!off.running(now));
    }

    #[test]
    fn the_menu_is_revealed_from_its_top_then_settles() {
        let now = Instant::now();
        let mut bar = bar();
        let mut a = settled(&bar, now);
        let opened = now + Duration::from_secs(1);
        bar.menu.open = true;
        a.update(&bar, None, opened);
        let start = a.motion(opened);
        assert_eq!(start.menu_reveal, Some(0.0));
        // Its button shows pressed at once, as a press does.
        assert!(start.blend(ControlId::ModeMenu).is_none());
        // As Snipping Tool's: 90 % shown 112 ms in.
        let most = a.motion(opened + Duration::from_millis(112)).menu_reveal;
        assert!(most.is_some_and(|p| (p - 0.9).abs() < 0.01), "{most:?}");
        // Still opening just before the menu's length, settled from it on.
        assert!(
            a.motion(opened + MENU_OPEN - Duration::from_millis(10))
                .menu_reveal
                .is_some()
        );
        let settled = opened + MENU_OPEN;
        assert_eq!(a.motion(settled), Motion::SETTLED);
        assert!(!a.running(settled));
    }

    #[test]
    fn the_menu_fades_out_over_167_ms_and_comes_back_from_where_it_got_to() {
        let now = Instant::now();
        let mut bar = bar();
        let mut a = settled(&bar, now);
        bar.menu.open = true;
        a.update(&bar, None, now);
        // Closed early in its opening: gone for input, it fades out as far as it was
        // revealed.
        let closed = now + MENU_OPEN / 8;
        let reached = a.motion(closed).menu_reveal.unwrap();
        bar.menu.open = false;
        a.update(&bar, None, closed);
        let m = a.motion(closed);
        assert_eq!(m.menu_reveal, None);
        let ghost = m.menu_ghost.as_ref().map(|(g, a)| (g.rect, *a));
        let start = Appear {
            opacity: 1.0,
            slide: 1.0,
            reveal: reached,
        };
        assert_eq!(ghost, Some((bar.menu.rect, start)));
        let half = a
            .motion(closed + CLOSE / 2)
            .menu_ghost
            .map(|(_, a)| a.opacity);
        assert!(
            half.is_some_and(|o| (o - 0.5).abs() < 0.01),
            "evenly: {half:?}"
        );
        assert!(a.menu_closing(closed + CLOSE - Duration::from_millis(1)));
        assert_eq!(a.motion(closed + CLOSE).menu_ghost, None);
        // Opened again while it fades: from how it looked, no jump, no new unrolling.
        let again = closed + CLOSE / 2;
        bar.menu.open = true;
        a.update(&bar, None, again);
        let m = a.motion(again);
        assert_eq!(m.menu_ghost, None);
        assert_eq!(m.menu_fade, half);
        assert!(m.menu_reveal.is_some_and(|r| (r - reached).abs() < 1e-6));
        assert_eq!(a.motion(again + MENU_OPEN), Motion::SETTLED);
        // Opened again once it has gone: revealed from its top.
        bar.menu.open = false;
        a.update(&bar, None, again + MENU_OPEN);
        let later = again + MENU_OPEN + CLOSE;
        bar.menu.open = true;
        a.update(&bar, None, later);
        assert_eq!(a.motion(later).menu_reveal, Some(0.0));
        assert_eq!(a.motion(later).menu_fade, None);
    }

    /// Every leave fades evenly (half gone at half the time), over 83 ms where the element
    /// slides back meanwhile and over [`CLOSE`] where it stays in place, while what moves
    /// keeps the accelerate curve over [`CLOSE`] (under a fifth of its way halfway through
    /// the fade); turned back halfway, it starts from there; with "Animation effects" off,
    /// gone at once.
    #[test]
    fn every_leave_fades_evenly_while_its_slide_accelerates() {
        let now = Instant::now();
        for (name, c, fade) in [
            ("menu", MENU, CLOSE),
            ("flyout", FLYOUT, MOVING_FADE),
            ("bar", BAR, MOVING_FADE),
            ("loupe", LOUPE, CLOSE),
            ("lens", LENS, CLOSE),
        ] {
            let mut p = Presence::shown_at_once(c, true);
            p.set(false, now);
            let half = now + fade / 2;
            let a = p.at(half);
            let slide = if c.close_to[1].is_some() {
                1.0 - accelerate(fade.as_secs_f32() / 2.0 / CLOSE.as_secs_f32())
            } else {
                1.0
            };
            assert!(
                a.is_some_and(|a| (a.opacity - 0.5).abs() < 0.01
                    && (a.slide - slide).abs() < 1e-3
                    && 1.0 - a.slide < 0.2),
                "{name}: {a:?}"
            );
            assert!(p.running(now + fade - Duration::from_millis(1)), "{name}");
            assert_eq!(p.at(now + fade), None, "{name}");
            p.set(true, half);
            assert_eq!(p.at(half), a, "{name}: back from where it got to");
            let mut off = Presence::shown_at_once(c, false);
            off.set(false, now);
            assert_eq!(off.at(now), None, "{name}: off");
            assert!(!off.shown() && !off.running(now), "{name}: off");
        }
    }

    #[test]
    fn a_look_blends_over_83_ms() {
        let now = Instant::now();
        let mut bar = bar();
        let mut a = settled(&bar, now);
        let id = bar.controls[0].id;
        bar.controls[0].state = ControlState::Hovered;
        a.update(&bar, None, now);
        assert!(
            a.motion(now + Duration::from_millis(80))
                .blend(id)
                .is_some()
        );
        assert_eq!(a.motion(now + Duration::from_millis(83)), Motion::SETTLED);
    }

    #[test]
    fn a_press_shows_at_once_and_its_release_blends() {
        let now = Instant::now();
        let mut bar = bar();
        let mut a = settled(&bar, now);
        let id = bar.controls[0].id;
        bar.controls[0].state = ControlState::Hovered;
        a.update(&bar, None, now);
        bar.controls[0].state = ControlState::Pressed;
        a.update(&bar, None, now + Duration::from_millis(20));
        assert!(
            a.motion(now + Duration::from_millis(20))
                .blend(id)
                .is_none()
        );
        let up = now + Duration::from_millis(200);
        bar.controls[0].state = ControlState::Hovered;
        a.update(&bar, None, up);
        let back = a.motion(up + Duration::from_millis(20)).blend(id).copied();
        assert!(
            back.is_some_and(|b| b.from == ControlState::Pressed && b.t < 1.0),
            "{back:?}"
        );
    }

    #[test]
    fn turning_back_starts_from_where_the_blend_got_to() {
        let now = Instant::now();
        let mut a = BarAnimations::new(true);
        let mut bar = bar();
        let id = bar.controls[0].id;
        a.update(&bar, None, now);
        let hovered = now + Duration::from_secs(1);
        bar.controls[0].state = ControlState::Hovered;
        a.update(&bar, None, hovered);
        let left = hovered + STATE_BLEND / 5;
        let reached = a.motion(left).blend(id).map_or(1.0, |b| b.t);
        assert!(reached > 0.3, "decelerating: well on its way, {reached}");
        bar.controls[0].state = ControlState::Normal;
        a.update(&bar, None, left);
        let back = a.motion(left).blend(id).map(|b| (b.from, b.t));
        // Hovered by `reached` before, so Normal by 1 - `reached` now: the look holds still.
        assert!(
            back.is_some_and(
                |(from, t)| from == ControlState::Hovered && (t - (1.0 - reached)).abs() < 0.01
            ),
            "{reached} {back:?}"
        );
    }

    /// A drop-down's chevron dips while its button is pressed, down over 83 ms and back
    /// over 167 ms from where it got to; buttons without a chevron never dip, and with
    /// "Animation effects" off it is at once.
    #[test]
    fn a_pressed_drop_down_s_chevron_dips_and_comes_back() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let at = |d: &Dips, now| d.shown(now).first().map_or(0.0, |x| x.1);
        let mut d = Dips::new(true);
        let press = [
            (ControlId::ModeMenu, ControlState::Pressed),
            (ControlId::Close, ControlState::Pressed),
        ];
        d.update(press.into_iter(), t0);
        assert_eq!(d.shown(t0), [(ControlId::ModeMenu, 0.0)]);
        assert!(d.running(ms(40)));
        assert!(
            at(&d, ms(40)) > 0.5,
            "decelerate: most of the way at half time"
        );
        // Down: no motion; the pressed look says where it is.
        assert_eq!(d.shown(ms(83)), []);
        assert!(!d.running(ms(83)));
        let settled = Motion {
            dips: d.shown(ms(83)),
            ..Motion::SETTLED
        };
        assert_eq!(settled.dip(ControlId::ModeMenu, true), 1.0);
        // Released halfway back up from the bottom: it starts from there.
        d.update(
            [(ControlId::ModeMenu, ControlState::Hovered)].into_iter(),
            ms(100),
        );
        assert_eq!(at(&d, ms(100)), 1.0);
        assert!(at(&d, ms(150)) < 1.0);
        assert!(d.running(ms(200)));
        assert_eq!(d.shown(ms(267)), []);
        assert!(!d.running(ms(267)));

        let mut off = Dips::new(false);
        off.update(
            [(ControlId::MoreTools, ControlState::Pressed)].into_iter(),
            t0,
        );
        assert_eq!(off.shown(t0), []);
        assert!(!off.running(t0));
    }

    #[test]
    fn settled_at_once_when_animations_are_off() {
        let now = Instant::now();
        let mut a = BarAnimations::new(false);
        let mut bar = bar();
        a.update(&bar, None, now);
        bar.menu.open = true;
        bar.controls[0].state = ControlState::Hovered;
        a.update(&bar, None, now);
        assert_eq!(a.motion(now), Motion::SETTLED);
    }

    #[test]
    fn the_outline_pulses_once_then_settles() {
        // Up over 83 ms, down over 250 ms, both on cubic-bezier(0, 0, 0, 1).
        let now = Instant::now();
        let mut a = settled(&bar(), now);
        a.flash(now);
        let at = |ms: u64| a.motion(now + Duration::from_millis(ms)).border_flash;
        assert_eq!(at(0), Some(0.0));
        // Full at the top of the pulse, dropping quickly after it, gone once over.
        assert!(at(83).is_some_and(|f| f > 0.99), "{:?}", at(83));
        assert!(at(150).is_some_and(|f| f > 0.0 && f < 0.5), "{:?}", at(150));
        assert!(at(300).is_some_and(|f| f > 0.0), "{:?}", at(300));
        assert_eq!(at(333), None);
        assert!(a.running(now + Duration::from_millis(332)));
        assert!(!a.running(now + Duration::from_millis(333)));
    }

    #[test]
    fn without_animations_the_pulse_shows_at_once_for_250_ms() {
        let now = Instant::now();
        let mut a = BarAnimations::new(false);
        a.flash(now);
        let at = |ms: u64| a.motion(now + Duration::from_millis(ms)).border_flash;
        assert_eq!(at(0), Some(1.0));
        assert_eq!(at(249), Some(1.0));
        assert_eq!(at(250), None);
        assert!(a.running(now + Duration::from_millis(100)));
    }

    #[test]
    fn a_hint_fades_in_and_out_over_167_ms() {
        // Windows' TAS_FADEIN and TAS_FADEOUT, linear.
        let now = Instant::now();
        let mut a = BarAnimations::new(true);
        a.show_hint(now);
        let at = |a: &BarAnimations, ms: u64| a.motion(now + Duration::from_millis(ms)).hint_fade;
        assert_eq!(at(&a, 0), Some(0.0));
        assert!(at(&a, 83).is_some_and(|o| (o - 83.0 / 167.0).abs() < 0.01));
        assert_eq!(at(&a, 167), None);
        // Another hint while it shows: no new fade.
        a.show_hint(now + Duration::from_millis(500));
        assert_eq!(at(&a, 500), None);
        // It fades out from when it is told, then settles.
        a.hide_hint(now + Duration::from_millis(1000), true);
        assert_eq!(at(&a, 1000), Some(1.0));
        assert!(a.running(now + Duration::from_millis(1100)));
        assert_eq!(at(&a, 1167), None);
        assert!(!a.running(now + Duration::from_millis(1167)));
        // Gone at once on a key or a press; no fades with Windows' "Animation effects" off.
        a.show_hint(now + Duration::from_millis(2000));
        a.hide_hint(now + Duration::from_millis(2100), false);
        assert_eq!(at(&a, 2100), None);
        // Told to go half way in, or to come back half way out: it turns back from there.
        let near = |o: Option<f32>, want: f32| o.is_some_and(|o| (o - want).abs() < 0.02);
        a.show_hint(now + Duration::from_millis(3000));
        a.hide_hint(now + Duration::from_millis(3083), true);
        assert!(near(at(&a, 3083), 83.0 / 167.0));
        assert!(near(at(&a, 3123), 43.0 / 167.0));
        a.show_hint(now + Duration::from_millis(3123));
        assert!(near(at(&a, 3123), 43.0 / 167.0));
        assert!(near(at(&a, 3163), 83.0 / 167.0));
        let mut off = BarAnimations::new(false);
        off.show_hint(now);
        assert_eq!(off.motion(now).hint_fade, None);
        off.hide_hint(now, true);
        assert!(!off.running(now));
    }

    #[test]
    fn hint_opacity_curve_matches_hint_fade_through_fade_in_out_and_reversal() {
        let now = Instant::now();
        let ms = |n: u64| now + Duration::from_millis(n);
        let mut a = BarAnimations::new(true);
        a.show_hint(now);
        assert!(a.running(ms(40)));
        assert!(!a.running_without_hint(ms(40)));
        let o = a.hint_opacity(ms(0)).unwrap();
        assert_eq!((o.from, o.to), (0.0, 1.0));
        assert!((o.at(ms(83)) - 83.0 / 167.0).abs() < 1e-4);
        assert!((o.at(ms(167)) - 1.0).abs() < 1e-4);

        // Replacing while shown preserves the same curve without restarting.
        a.show_hint(ms(500));
        assert_eq!(a.hint_opacity(ms(500)), Some(o));

        // Mid-fade reversal out then back in matches `hint_fade` at every timestamp.
        a.hide_hint(ms(1000), true);
        let out = a.hint_opacity(ms(1000)).unwrap();
        assert_eq!((out.from, out.to), (1.0, 0.0));
        assert!((out.at(ms(1083)) - a.hint_fade(ms(1083)).unwrap()).abs() < 1e-4);
        assert_eq!(a.hint_opacity(ms(1167)), None);

        a.show_hint(ms(2000));
        a.hide_hint(ms(2083), true);
        let mid_out = a.hint_opacity(ms(2123)).unwrap();
        assert!((mid_out.at(ms(2123)) - a.hint_fade(ms(2123)).unwrap()).abs() < 1e-4);
        a.show_hint(ms(2123));
        let rev_in = a.hint_opacity(ms(2123)).unwrap();
        assert!((rev_in.at(ms(2163)) - a.hint_fade(ms(2163)).unwrap()).abs() < 1e-4);

        // Immediate hide clears opacity right away.
        a.hide_hint(ms(2170), false);
        assert_eq!(a.hint_opacity(ms(2170)), None);
    }

    #[test]
    fn a_flyout_slides_open_over_167_ms_and_fades_over_83() {
        let now = Instant::now();
        let mut a = settled(&bar(), now);
        let f = a_flyout();
        a.set_flyout(Some(&f), now);
        let at =
            |a: &BarAnimations, ms: u64| a.motion(now + Duration::from_millis(ms)).flyout_reveal;
        assert_eq!(at(&a, 0), Some(0.0));
        // The slide on cubic-bezier(0, 0, 0, 1), most of the way early and in place within
        // the fade, which is even over 83 ms; then no more frames.
        let slide = |ms: u64| a.motion(now + Duration::from_millis(ms)).flyout_slide;
        assert!(slide(33).is_some_and(|s| s > 0.8), "{:?}", slide(33));
        assert!(at(&a, 33).is_some_and(|t| (t - 33.0 / 83.0).abs() < 1e-3));
        assert_eq!((slide(80), at(&a, 83)), (Some(1.0), None));
        assert!(a.running(now + Duration::from_millis(82)));
        assert!(!a.running(now + Duration::from_millis(83)));
        // Closed, it is gone for input and fades out evenly over 83 ms while it slides
        // back on accelerate; opened again meanwhile, it comes back from there; once gone,
        // it opens from the start.
        let ghost = |a: &BarAnimations, ms: u64| {
            a.motion(now + Duration::from_millis(ms))
                .flyout_ghost
                .map(|(g, t)| (g.kind, t))
        };
        a.set_flyout(None, now + Duration::from_millis(300));
        assert_eq!(at(&a, 300), None);
        assert_eq!(ghost(&a, 300), Some((f.kind, Appear::IN)));
        let half = ghost(&a, 341).map(|(_, t)| t);
        assert!(
            half.is_some_and(|t| (t.opacity - 0.5).abs() < 0.01 && t.slide > 0.9 && t.slide < 1.0),
            "{half:?}"
        );
        assert!(!a.flyout_open());
        a.set_flyout(Some(&f), now + Duration::from_millis(341));
        assert_eq!(at(&a, 341), half.map(|t| t.opacity));
        let slide = a.motion(now + Duration::from_millis(341)).flyout_slide;
        assert_eq!(slide, half.map(|t| t.slide));
        assert_eq!(ghost(&a, 341), None);
        a.set_flyout(None, now + Duration::from_millis(1000));
        assert_eq!(ghost(&a, 1083), None);
        assert!(!a.running(now + Duration::from_millis(1083)));
        a.set_flyout(Some(&f), now + Duration::from_millis(1200));
        assert_eq!(at(&a, 1200), Some(0.0));
        // Off with Windows' "Animation effects".
        assert_eq!(flyout_opening(Duration::ZERO, false), None);
    }

    #[test]
    fn the_toolbar_fades_and_slides_in_on_windows_popup_timing() {
        // Windows' TAS_SHOWPOPUP, as WinUI's PopupThemeTransition
        // plays it, the fade started at once.
        let now = Instant::now();
        let mut a = settled(&bar(), now);
        let strip = bar();
        a.set_toolbar(Some(&strip), now);
        let at = |a: &BarAnimations, ms: u64| {
            a.motion(now + Duration::from_millis(ms))
                .toolbar_entrance
                .map(|e| (e.opacity, e.slide))
        };
        assert_eq!(at(&a, 0), Some((0.0, 0.0)));
        // Linear fade over 83 ms; the slide on cubic-bezier(0.1, 0.9, 0.2, 1) over 367 ms,
        // aimed past its place: in place before the fade is over, and then it is done.
        assert!(at(&a, 20).is_some_and(|(_, s)| s > 0.6 && s < 1.0));
        assert!(at(&a, 41).is_some_and(|(o, _)| (o - 41.0 / 83.0).abs() < 0.01));
        assert!(at(&a, 82).is_some_and(|(o, s)| o < 1.0 && s == 1.0));
        assert_eq!(at(&a, 83), None);
        assert!(a.running(now + Duration::from_millis(82)));
        assert!(!a.running(now + Duration::from_millis(83)));
        // Told again while shown, it does not start over; hidden, it fades out and slides
        // back; shown once gone, it enters again.
        a.set_toolbar(Some(&strip), now + Duration::from_millis(400));
        assert_eq!(at(&a, 400), None);
        a.set_toolbar(None, now + Duration::from_millis(500));
        let ghost = a.motion(now + Duration::from_millis(500)).toolbar_ghost;
        assert!(ghost.is_some_and(|(b, e)| b.rect == strip.rect && e.opacity == 1.0));
        assert!(
            a.motion(now + Duration::from_millis(667))
                .toolbar_ghost
                .is_none()
        );
        a.set_toolbar(Some(&strip), now + Duration::from_millis(700));
        assert_eq!(at(&a, 700), Some((0.0, 0.0)));
        // Off with Windows' "Animation effects": in place at once, gone at once.
        let mut off = BarAnimations::new(false);
        off.update(&bar(), None, now);
        off.set_toolbar(Some(&strip), now);
        assert_eq!(off.motion(now), Motion::SETTLED);
        off.set_toolbar(None, now);
        assert_eq!(off.motion(now), Motion::SETTLED);
    }

    #[track_caller]
    fn check_running(a: &BarAnimations, now: Instant) {
        for ms in (0..300).step_by(7) {
            let t = now + Duration::from_millis(ms);
            assert_eq!(a.running(t), a.motion(t) != Motion::SETTLED, "{ms} ms");
        }
    }

    #[test]
    fn a_copy_button_s_check_cross_fades_with_the_bar_s_motion() {
        let now = Instant::now();
        let mut bar = picker_bar();
        let mut a = settled(&bar, now);
        for c in &mut bar.controls {
            c.copied = c.id == ControlId::HexValue;
        }
        a.update(&bar, None, now);
        let fades = a.motion(now + Duration::from_millis(100)).copy_fades;
        assert_eq!(
            fades.iter().map(|f| f.id).collect::<Vec<_>>(),
            [ControlId::HexValue]
        );
        check_running(&a, now);
        assert!(!a.running(now + Duration::from_millis(250)));
    }

    #[test]
    fn a_tooltip_fades_in_and_out_over_167_ms_as_the_hint() {
        let now = Instant::now();
        let mut a = settled(&bar(), now);
        let tip = Tooltip {
            text: "Copy".into(),
            rect: Rect {
                left: 10,
                top: 10,
                right: 60,
                bottom: 40,
            },
            crumb: None,
        };
        a.set_tooltip(Some(&tip), now);
        let fade = |a: &BarAnimations, ms: u64| a.motion(now + Duration::from_millis(ms));
        assert_eq!(fade(&a, 0).tooltip_fade, Some(0.0));
        let half = fade(&a, 83).tooltip_fade;
        assert!(
            half.is_some_and(|o| (o - 83.0 / 167.0).abs() < 0.01),
            "{half:?}"
        );
        assert_eq!(fade(&a, 167).tooltip_fade, None);
        // Another button's tooltip takes its place without a new fade.
        let other = Tooltip {
            text: "Close".into(),
            ..tip.clone()
        };
        a.set_tooltip(Some(&other), now + Duration::from_millis(300));
        assert_eq!(fade(&a, 300).tooltip_fade, None);
        // It goes: gone for input, it fades out linearly.
        a.set_tooltip(None, now + Duration::from_millis(400));
        let ghost = fade(&a, 483)
            .tooltip_ghost
            .map(|(t, o)| (t.text.clone(), o));
        assert!(
            ghost
                .as_ref()
                .is_some_and(|(t, o)| t == "Close" && (o - 84.0 / 167.0).abs() < 0.01),
            "{ghost:?}"
        );
        assert!(!a.running(now + Duration::from_millis(567)));
        // Off with Windows' "Animation effects".
        let mut off = BarAnimations::new(false);
        off.update(&bar(), None, now);
        off.set_tooltip(Some(&tip), now);
        assert_eq!(off.motion(now), Motion::SETTLED);
        off.set_tooltip(None, now);
        assert_eq!(off.motion(now), Motion::SETTLED);
    }

    #[test]
    fn running_agrees_with_the_motion() {
        let now = Instant::now();
        let mut a = BarAnimations::new(true);
        let mut bar = bar();
        a.update(&bar, None, now);
        bar.menu.open = true;
        bar.controls[0].state = ControlState::Hovered;
        a.update(&bar, None, now);
        check_running(&a, now);
    }

    fn highlights() -> Highlights {
        let words = snip_text::Recognised {
            lines: vec![snip_text::Line {
                words: vec![snip_text::Word {
                    text: "Hello".to_owned(),
                    height: None,
                    rect: snip_geometry::RectF {
                        left: 0.0,
                        top: 0.0,
                        right: 40.0,
                        bottom: 16.0,
                    },
                }],
            }],
        };
        Highlights {
            lines: Arc::new(super::super::WordLines::of(&words)),
            words: Arc::new(words),
            selected: None,
            hovered: None,
            origin: Point { x: 10, y: 10 },
        }
    }

    #[test]
    fn a_covered_chip_fades_while_its_neighbour_stays() {
        let now = Instant::now();
        let mut a = settled(&bar(), now);
        let chips: Vec<_> = (0..2)
            .map(|id| {
                crate::qr_chip(
                    monitor().bounds,
                    monitor().bounds,
                    100,
                    format!("code {id}"),
                    snip_text::QrKind::Link,
                    id,
                )
            })
            .collect();
        a.set_chips(Some(&chips), now);
        let hide = now + HINT_FADE;
        assert!(!a.running(hide));
        let kept = vec![chips[1].clone()];
        a.set_chips(Some(&kept), hide);
        let back = hide + HINT_FADE / 2;
        assert!(a.running(back));
        let half = a.motion(back);
        assert!(half.chips_fade.is_empty());
        assert_eq!(half.chips_ghost.len(), 1);
        let (leaving, opacity) = &half.chips_ghost[0];
        assert_eq!(**leaving, chips[0]);
        assert!((*opacity - 0.5).abs() < 0.001);
        a.set_chips(Some(&chips), back);
        assert!(a.running(back));
        let returning = a.motion(back);
        assert!(returning.chips_ghost.is_empty());
        assert_eq!(returning.chips_fade, [(chips[0].copy.id, *opacity)]);
        // Another scan's code in its place meanwhile comes in on its own.
        let mut other = a.clone();
        let mut new = chips.clone();
        new[0].label = "another code".into();
        other.set_chips(None, back);
        other.set_chips(Some(&new), back);
        let m = other.motion(back);
        assert!(m.chips_fade.contains(&(new[0].copy.id, 0.0)));
        assert!(!a.running(back + HINT_FADE));
        a.set_enabled(false);
        a.set_chips(Some(&kept), back + HINT_FADE);
        assert!(a.motion(back + HINT_FADE).chips_ghost.is_empty());
        assert!(!a.running(back + HINT_FADE));
    }

    #[test]
    fn scan_highlights_and_qr_chips_fade_in_and_out_as_tips() {
        // They appear and go with a tooltip's fade, 167 ms linear, and turn
        // back from where they got to.
        let now = Instant::now();
        let at = |a: &BarAnimations, ms: u64| a.motion(now + Duration::from_millis(ms));
        let words = highlights();
        let chip = super::super::qr_chip(
            Rect {
                left: 100,
                top: 100,
                right: 200,
                bottom: 200,
            },
            monitor().bounds,
            100,
            "https://example.com".to_owned(),
            snip_text::QrKind::Link,
            0,
        );
        let chips = vec![chip];
        let mut a = settled(&bar(), now);
        a.set_words(Some(&words), now);
        a.set_chips(Some(&chips), now);
        let m = at(&a, 0);
        assert_eq!(m.words_fade, Some(0.0));
        assert_eq!(m.chips_fade, [(ControlId::QrCopy(0), 0.0)]);
        let half = at(&a, 83);
        assert!(
            half.words_fade
                .is_some_and(|o| (o - 83.0 / 167.0).abs() < 0.01)
        );
        assert_eq!(
            half.chips_fade,
            [(ControlId::QrCopy(0), half.words_fade.unwrap())]
        );
        let m = at(&a, 167);
        assert_eq!(m.words_fade, None);
        assert!(m.chips_fade.is_empty());
        assert!(!a.running(now + HINT_FADE));
        // A new selection of the same words is no new appearance.
        let mut selected = words.clone();
        selected.selected = Some((
            snip_text::WordIndex { line: 0, word: 0 },
            snip_text::WordIndex { line: 0, word: 0 },
        ));
        a.set_words(Some(&selected), now + HINT_FADE);
        assert_eq!(at(&a, 167).words_fade, None);
        // Scan text turned off: they go for input at once and fade out over 167 ms.
        let off = now + Duration::from_millis(200);
        a.set_words(None, off);
        a.set_chips(None, off);
        let m = at(&a, 200 + 42);
        let ghost = m.words_ghost.as_ref().map(|(w, o)| (w.selected, *o));
        assert!(
            ghost.is_some_and(|(s, o)| s == selected.selected && (o - 125.0 / 167.0).abs() < 0.01),
            "{ghost:?}"
        );
        assert_eq!(m.chips_ghost.len(), 1);
        assert_eq!(Some(m.chips_ghost[0].1), ghost.map(|(_, o)| o));
        // Back on halfway: they come back from where they got to, no ghost.
        let back = off + Duration::from_millis(42);
        a.set_words(Some(&selected), back);
        let m = a.motion(back);
        assert!(m.words_ghost.is_none(), "{m:?}");
        assert!(
            m.words_fade
                .is_some_and(|o| (o - 125.0 / 167.0).abs() < 0.01)
        );
        // A new scan's highlights cross-fade with the old ones.
        let fresh = highlights();
        a.set_words(Some(&fresh), now + Duration::from_secs(1));
        let m = a.motion(now + Duration::from_secs(1));
        assert!(
            m.words_ghost.is_some() && m.words_fade == Some(0.0),
            "{m:?}"
        );
        // Off with Windows' "Animation effects": shown and gone at once.
        let mut off = BarAnimations::new(false);
        off.update(&bar(), None, now);
        off.set_words(Some(&words), now);
        off.set_chips(Some(&chips), now);
        assert_eq!(off.motion(now), Motion::SETTLED);
        off.set_words(None, now);
        off.set_chips(Some(&Vec::new()), now);
        assert_eq!(off.motion(now), Motion::SETTLED);
        assert!(!off.running(now));
    }

    #[test]
    fn a_quick_leave_fades_out_over_83_ms_fast_first() {
        assert_eq!(quick_leave(Duration::ZERO, true), Some(1.0));
        let half = quick_leave(QUICK_LEAVE / 2, true);
        assert!(half.is_some_and(|o| o > 0.0 && o < 0.25), "{half:?}");
        assert_eq!(quick_leave(QUICK_LEAVE, true), None);
        // At once with Windows' "Animation effects" off.
        assert_eq!(quick_leave(Duration::ZERO, false), None);
    }

    #[test]
    fn record_morph_panel_clamps_out_of_range_and_nan() {
        let from = Arc::new(bar());
        let to = Arc::new(bar().translate(40, 20));
        let state = RecordBarState {
            paused: false,
            elapsed_ms: 0,
            system_sound: true,
            mic: super::super::RecMic::Off,
        };
        let panel_at = |t: f32| {
            RecordMorph {
                from: Arc::clone(&from),
                to: Arc::clone(&to),
                state,
                t,
            }
            .panel()
        };
        assert_eq!(panel_at(-0.5), RectF::from(from.rect));
        assert_eq!(panel_at(f32::NAN), RectF::from(from.rect));
        assert_eq!(panel_at(1.5), RectF::from(to.rect));
    }
}
