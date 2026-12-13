//! The "Screenshot copied to clipboard" toast window. It
//! says "Screenshot copied and saved" when the screenshot is auto-saved too, "Colour
//! copied" with the colour's swatch and value for the colour picker's, and any other line
//! it is given ([`ToastSays`]).
//!
//! A topmost transient window ([`super::transient`]) at the top centre of the work area of
//! the monitor the capture came from, with Windows' acrylic behind it. It never takes the
//! focus or any input: clicks go through it to what is under it. It enters, stays its
//! kind's hold ([`ToastKind::hold`], [`HOLD`] for what was done) and leaves as
//! [`TOAST_MOTION`] says (a drop while fading in, then a fade out without moving), and
//! closes itself. With Windows' "Animation effects" off it appears and goes at once.
//!
//! A newer toast on the same monitor takes the place of one still showing
//! ([`Toast::show`] with the old one): the window stays where it is, at the opacity it
//! has, with no second entrance; the content cross-fades over 83 ms on decelerate and the
//! hold starts again ([`replaced`]), PrtScn's too. One on another monitor leaves as it
//! would at its hold's end, while the newer one enters in a window of its own. A capture that opens the overlay takes
//! the window above its own and has the toast leave there quickly ([`Toast::cover`]).
//!
//! Its life is a pure function of the time since it showed ([`toast_frame`]), or since a
//! newer toast took its place ([`toast_frame_at`]). Its content is painted when it shows
//! and when another takes its place; its motion only fades and moves the window
//! ([`transient::Placement`]). While it moves, [`Toast::frame_waits`] gives the compositor
//! clock's handle ([`transient::FrameClock`]) for the owner's message loop to wait on, and
//! [`Toast::on_frame`] makes the frame; while it holds, a timer on its window wakes the
//! loop when the leave starts. It lives on the thread that made it, which must run a
//! message loop.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect};
use snip_win::{WinError, animations_enabled, is_dark_mode};
use tracing::info;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::DefWindowProcW;
use windows::core::{PCWSTR, w};

use super::transient::{self, Frame, Host, HostSlot, Phase, Placement, TOAST_MOTION};
use crate::painter::Painter;
use crate::renderer::Renderer;
use crate::{
    PREVIEW_BLEND, Surface, ToastKind, ToastLayout, ToastMessage, ToastSays, ToastView,
    paint_toast, paint_toast_surface, quick_leave, replace_progress, toast_layout,
    toast_message_width, toast_rect, toast_text_width,
};

/// How long the toast of something done stays at rest between its entrance and its leave:
/// as in the approved motion clip, which starts the leave 1.75 s after the entrance. Other
/// kinds hold their own time ([`ToastKind::hold`]).
pub const HOLD: Duration = ToastKind::Done.hold();
/// How long the owner's loop sleeps at `now` before the hold ending at `leave_at` needs a
/// frame: its timed wait is the hold's timer (a `WM_TIMER` is low priority and came over
/// 30 ms late in 13 of 43 toasts). Whole milliseconds rounded up, so it wakes at the leave,
/// not before; at least 1.
pub fn hold_wait_ms(leave_at: Instant, now: Instant) -> u32 {
    let left = leave_at.saturating_duration_since(now);
    u32::try_from(left.as_micros().div_ceil(1000).max(1)).unwrap_or(u32::MAX)
}
/// The window class.
const CLASS: PCWSTR = w!("snip.toast");
/// The window's name, read by Narrator: what it says ([`ToastSays::text`]).
const NAME: PCWSTR = w!("Screenshot copied to clipboard");
const NAME_SAVED: PCWSTR = w!("Screenshot copied and saved");
const NAME_WINDOW: PCWSTR = w!("Window copied to clipboard");
const NAME_TEXT: PCWSTR = w!("Text copied");

/// The window's name for what it says: a static name for the fixed texts; any other line,
/// and a colour's ("Colour copied, #07C82C"), made wide into `buf`, which the name borrows.
fn name_of(says: ToastSays, buf: &mut Vec<u16>) -> PCWSTR {
    match says {
        ToastSays::Copied => NAME,
        ToastSays::CopiedAndSaved => NAME_SAVED,
        ToastSays::ColourCopied(c) => {
            let line = format!("{}, {}", says.text(), c.value());
            buf.clear();
            buf.extend(line.encode_utf16().chain(std::iter::once(0)));
            PCWSTR(buf.as_ptr())
        }
        ToastSays::WindowCopied => NAME_WINDOW,
        ToastSays::TextCopied => NAME_TEXT,
        ToastSays::Say(_, text) => {
            buf.clear();
            buf.extend(text.encode_utf16().chain(std::iter::once(0)));
            PCWSTR(buf.as_ptr())
        }
    }
}

/// How long the toast's entrance takes: none with `animate` false.
fn entrance_time(animate: bool) -> Duration {
    if animate {
        TOAST_MOTION.enter_move.max(TOAST_MOTION.enter_fade)
    } else {
        Duration::ZERO
    }
}

/// The toast's frame `now`, `start` being when it showed, holding `hold` at rest, with
/// `animate` false when Windows' "Animation effects" are off; `None` once it is gone. A
/// frame's `done` means it is at rest and needs no frames until the hold ends.
pub(crate) fn toast_frame(
    start: Instant,
    now: Instant,
    hold: Duration,
    animate: bool,
) -> Option<Frame> {
    let leave_at = start + entrance_time(animate) + hold;
    toast_frame_at(Phase::enter(&TOAST_MOTION, start), leave_at, now, animate)
}

/// The toast's frame `now`, entering as `enter` says until `leave_at`, then leaving;
/// `None` once it is gone.
pub(crate) fn toast_frame_at(
    enter: Phase,
    leave_at: Instant,
    now: Instant,
    animate: bool,
) -> Option<Frame> {
    let m = &TOAST_MOTION;
    if now < leave_at {
        return Some(transient::frame(m, enter, now, animate));
    }
    let leaving = Phase::Leaving {
        start: leave_at,
        from_opacity: 1.0,
        from_offset: 0.0,
    };
    let f = transient::frame(m, leaving, now, animate);
    (!f.done).then_some(f)
}

/// How a toast goes on when a newer one takes its place at `now`: the old one entered as
/// `enter` and was to leave at `leave_at`; the newer one holds `hold`. Its frame at `now`
/// is the old one's (the window keeps its place and opacity): still entering, the entrance
/// goes on and the hold counts from its end; at rest, the hold starts again now; leaving,
/// it comes back from where it got to, as an entrance, and then holds.
pub(crate) fn replaced(
    enter: Phase,
    leave_at: Instant,
    now: Instant,
    hold: Duration,
    animate: bool,
) -> (Phase, Instant) {
    let entrance = entrance_time(animate);
    if now < leave_at || !animate {
        let entered = match enter {
            Phase::Entering { start, .. } => start + entrance,
            Phase::Shown | Phase::Leaving { .. } => now,
        };
        return (enter, entered.max(now) + hold);
    }
    let (from_opacity, from_offset) = toast_frame_at(enter, leave_at, now, animate)
        .map_or((0.0, TOAST_MOTION.enter_offset), |f| (f.opacity, f.offset));
    let back = Phase::Entering {
        start: now,
        from_opacity,
        from_offset,
    };
    (back, now + entrance + hold)
}

/// The toast's motion (`enter`, leaving at `leave_at`) moved later by the time from
/// `placed_at`, the moment of the frame its window last showed, to `now`: its frame at `now`
/// is that frame, and the entrance or leave goes on from there.
pub(crate) fn resumed(
    enter: Phase,
    leave_at: Instant,
    placed_at: Instant,
    now: Instant,
) -> (Phase, Instant) {
    let late = now.saturating_duration_since(placed_at);
    let enter = match enter {
        Phase::Entering {
            start,
            from_opacity,
            from_offset,
        } => Phase::Entering {
            start: start + late,
            from_opacity,
            from_offset,
        },
        Phase::Leaving {
            start,
            from_opacity,
            from_offset,
        } => Phase::Leaving {
            start: start + late,
            from_opacity,
            from_offset,
        },
        Phase::Shown => Phase::Shown,
    };
    (enter, leave_at + late)
}

/// A leave started before the hold's end, from where the toast was ([`Toast::cover`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Cut {
    /// When it began.
    pub(crate) start: Instant,
    /// The opacity and offset (DIPs) of the frame last shown.
    pub(crate) from_opacity: f32,
    pub(crate) offset: f32,
    /// Over [`crate::QUICK_LEAVE`] on decelerate (something takes the toast's place at once)
    /// rather than the toast's own even leave over [`TOAST_MOTION`]'s `leave`.
    pub(crate) quick: bool,
}

/// The frame of a toast going as `cut` says, `now`; `None` once gone, and at once with
/// `animate` false. It fades without moving.
pub(crate) fn cut_frame(cut: Cut, now: Instant, animate: bool) -> Option<Frame> {
    if !animate {
        return None;
    }
    let elapsed = now.saturating_duration_since(cut.start);
    let left = if cut.quick {
        quick_leave(elapsed, true)?
    } else {
        let t = elapsed.as_secs_f32() / TOAST_MOTION.leave.as_secs_f32();
        (t < 1.0).then_some(1.0 - t)?
    };
    Some(Frame {
        opacity: cut.from_opacity * left,
        offset: cut.offset,
        done: false,
    })
}

/// The old toast's content while a newer one's cross-fades over it.
struct Replaced {
    /// Its layout, in the window as it is now.
    layout: ToastLayout,
    message: ToastMessage<'static>,
    /// When the newer one took its place.
    since: Instant,
}

/// Paints the toast `to` taking the place of `from`, `t` of the way (0.0 to 1.0): `to`'s
/// surface once, `from`'s icon and text fading out and `to`'s fading in.
fn paint_replacing(p: &mut Painter<'_>, from: &ToastView<'_>, to: &ToastView<'_>, t: f32) {
    paint_toast_surface(p, to);
    let insides = |p: &mut Painter<'_>, view: &ToastView<'_>| {
        paint_toast(
            p,
            &ToastView {
                surface: Surface::SystemFlat,
                ..*view
            },
        );
    };
    if t < 1.0 {
        p.opacity(1.0 - t, |p| insides(p, from));
    }
    if t > 0.0 {
        p.opacity(t, |p| insides(p, to));
    }
}

/// The "copied" toast. It closes itself after its leave (see [`Toast::is_open`]);
/// dropping it closes it at once. Its window waits hidden in a [`HostSlot`] between two
/// toasts ([`Toast::prepare`]).
///
/// It belongs to the thread that showed it, which must run a message loop and, while
/// [`Toast::frame_waits`] gives `Some`, call [`Toast::on_frame`].
pub struct Toast {
    /// The window, until it closes and goes back to `slot`.
    host: Option<Host>,
    slot: HostSlot,
    /// Painting failed: the window is destroyed rather than kept.
    broken: bool,
    layout: ToastLayout,
    message: ToastMessage<'static>,
    /// How long it holds at rest: its kind's.
    hold: Duration,
    dark: bool,
    surface: Surface,
    /// Left and top of the window at rest, on the virtual desktop, and the scale there.
    origin: Point,
    scale: u32,
    /// What the window shows now.
    placed: Placement,
    /// The moment of the motion `placed` shows ([`resumed`]).
    placed_at: Instant,
    /// The content must be painted again, at the next frame.
    stale: bool,
    /// Consecutive compositor ticks where painting was deferred waiting for the swap chain;
    /// capped at [`MAX_FRAME_DEFERS`] so hidden/occluded windows never stall or spin at 240 Hz.
    deferred: u8,
    /// Its entrance: from nothing when it showed, or going on, or coming back, when a
    /// newer toast took its place ([`replaced`]).
    enter: Phase,
    /// When the hold ends and the leave begins ([`Toast::hold_ends_at`]).
    leave_at: Instant,
    /// The old toast's content while this one cross-fades over it.
    replacing: Option<Replaced>,
    /// Leaving before its hold's end ([`Toast::cover`]).
    cut: Option<Cut>,
    /// The toast this one replaced on another monitor, leaving meanwhile ([`Toast::show`]).
    gone: Option<Box<Toast>>,
    animate: bool,
    /// When each frame of the entrance came ([`Toast::entrance_frames`]); `None` with
    /// Windows' "Animation effects" off.
    entrance: Option<Vec<Instant>>,
    /// The entrance is at rest: no more of its frames are kept.
    entered: bool,
    /// How long its show's steps took.
    steps: ShowSteps,
}

/// How long the steps of a toast's show took, in ms, for the owner's log: placing its
/// hidden window (where it goes, its text measured, its name, opacity, place and buffers),
/// painting and presenting its first frame there, and showing the window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ShowSteps {
    /// Placing the hidden window.
    pub place_ms: f64,
    /// Painting and presenting its first frame.
    pub paint_ms: f64,
    /// Showing the window.
    pub show_ms: f64,
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// A toast painted and presented while its window stays hidden ([`Toast::stage`]), for the
/// moment it is wanted: then [`StagedToast::show`] only names, places and shows the window.
/// Dropped unshown, its window goes back to its slot, hidden.
pub struct StagedToast {
    toast: Toast,
    area: Rect,
    says: ToastSays,
    /// Where its window goes and at what opacity, when it shows.
    window: Rect,
    opacity: f32,
}

impl StagedToast {
    /// Whether it is the toast [`Toast::show`] would make for `area` saying `says`.
    pub fn is_for(&self, area: Rect, says: ToastSays) -> bool {
        self.area == area && self.says == says
    }

    /// Shows it: its window's calls, all at once (name, opacity, place at the top of the
    /// topmost windows, shown), then as [`Toast::show`]'s, the motion and the hold counting
    /// from now.
    pub fn show(self) -> Toast {
        let t = Instant::now();
        let StagedToast {
            toast,
            says,
            window,
            opacity,
            ..
        } = self;
        let mut name_buf = Vec::new();
        let name = name_of(says, &mut name_buf);
        if let Some(host) = toast.host.as_ref() {
            // A window waiting in its slot is at opacity 0 ([`Host::hide`], made at 0).
            let opacity = (transient::alpha(opacity) != 0).then_some(opacity);
            host.put(window, opacity, name, true);
            transient::shown(host.hwnd());
        }
        toast.shown(t)
    }
}

/// How many entrance frames a toast keeps room for when it shows: its 250 ms at 500 Hz, so
/// no frame allocates.
const ENTRANCE_FRAMES: usize = 128;
/// Maximum consecutive compositor frames to defer painting while waiting for a waitable
/// swap-chain signal before painting anyway so a hidden/occluded surface never stalls.
const MAX_FRAME_DEFERS: u8 = 2;

/// Decides whether a stale transient frame should paint on this tick, capping defers at
/// [`MAX_FRAME_DEFERS`].
fn should_paint_frame(ready: bool, deferred: &mut u8) -> bool {
    if ready || *deferred >= MAX_FRAME_DEFERS {
        *deferred = 0;
        true
    } else {
        *deferred = deferred.saturating_add(1);
        false
    }
}

/// Text widths already measured, by text and scale: measuring makes a Direct2D target.
#[derive(Debug, Default)]
pub(crate) struct TextWidths(Vec<((ToastSays, u32), f32)>);

impl TextWidths {
    /// The width of the text `says` at `scale`, from `measure` the first time.
    pub(crate) fn get_or_measure(
        &mut self,
        says: ToastSays,
        scale: u32,
        measure: impl FnOnce() -> Result<f32, WinError>,
    ) -> Result<f32, WinError> {
        if let Some(&(_, w)) = self.0.iter().find(|(k, _)| *k == (says, scale)) {
            return Ok(w);
        }
        let w = measure()?;
        self.0.push(((says, scale), w));
        Ok(w)
    }
}

thread_local! {
    static WIDTHS: RefCell<TextWidths> = RefCell::default();
}

/// The width of the toast's line `says` at `scale`, measured once per thread; a colour's
/// value each time, so the kept widths never grow with the colours picked.
fn text_width(renderer: &Renderer, says: ToastSays, scale: u32) -> Result<f32, WinError> {
    let message = ToastMessage {
        kind: says.kind(),
        text: says.text(),
    };
    if let ToastSays::ColourCopied(_) = says {
        return toast_message_width(renderer, &message, scale);
    }
    WIDTHS.with(|w| {
        w.borrow_mut().get_or_measure(says, scale, || {
            toast_text_width(renderer, says.text(), scale)
        })
    })
}

/// Where the toast goes for a capture with bounds `area` on the virtual desktop, and the
/// scale there, for the text `says`.
fn toast_place(renderer: &Renderer, area: Rect, says: ToastSays) -> Result<(Rect, u32), WinError> {
    let (work, scale) = transient::work_area_for(area)?;
    Ok((
        toast_rect(work, scale, text_width(renderer, says, scale)?),
        scale,
    ))
}

impl Toast {
    /// Makes the toast's window, hidden, where a toast for the primary monitor goes, and
    /// leaves it in `slot` for [`Toast::show`]: making it takes long enough to stall the
    /// overlay's exit fade if it waited for the first toast. Both screenshot texts are
    /// measured now, and the buffers fit the wider, so neither of those toasts measures or
    /// resizes anything; another text ([`ToastSays::Say`] and the rest) is measured the
    /// first time it shows, and its buffers grow if it is wider.
    pub fn prepare(renderer: &Renderer, slot: &HostSlot) -> Result<(), WinError> {
        if slot.borrow().is_some() {
            return Ok(());
        }
        let (work, _) = transient::primary_work_area()?;
        let (plain, _) = toast_place(renderer, work, ToastSays::Copied)?;
        let (saved, _) = toast_place(renderer, work, ToastSays::CopiedAndSaved)?;
        let wider = if saved.right - saved.left > plain.right - plain.left {
            saved
        } else {
            plain
        };
        let host = Host::new(renderer, CLASS, NAME, Some(wndproc), wider, true)?;
        *slot.borrow_mut() = Some(host);
        Ok(())
    }

    /// Shows the toast at the top centre of the work area of the monitor that holds most
    /// of `area` (the capture's bounds, physical pixels on the virtual desktop), saying
    /// `says`. Uses the window waiting in `slot`, or
    /// makes one; `renderer` is the one that made it (the toast does not keep it).
    ///
    /// `old`, a toast still showing, gives up its place: on the same monitor the new one
    /// takes its window where it is, at its opacity, without a second entrance (see the
    /// module's documentation); elsewhere it leaves as at its hold's end ([`Toast::leaving`]),
    /// the new one entering in another window.
    pub fn show(
        renderer: &Renderer,
        slot: &HostSlot,
        area: Rect,
        says: ToastSays,
        old: Option<Toast>,
    ) -> Result<Toast, WinError> {
        let t = Instant::now();
        let (placed, scale) = toast_place(renderer, area, says)?;
        let mut gone = None;
        if let Some(mut old) = old {
            if old.takes(placed, scale, Instant::now()) {
                old.take_place(placed, scale, says)?;
                return Ok(old);
            }
            gone = old.leaving();
        }
        let (mut toast, ..) = Toast::hidden(renderer, slot, placed, scale, says, t, true)?;
        toast.gone = gone;
        Ok(toast.reveal())
    }

    /// What [`Toast::show`] does for a toast saying `says` for `area` without a window call:
    /// its window's buffers fitted, its first frame painted and presented while hidden, so
    /// that the moment it is wanted only [`StagedToast::show`] is left. It makes no window
    /// call (they hold the window manager's lock, which the clipboard's thread waits for),
    /// unless the slot has no window or the theme changed. Not for a toast that would take
    /// the place of one still showing: that one goes through [`Toast::show`].
    pub fn stage(
        renderer: &Renderer,
        slot: &HostSlot,
        area: Rect,
        says: ToastSays,
    ) -> Result<StagedToast, WinError> {
        let t = Instant::now();
        let (placed, scale) = toast_place(renderer, area, says)?;
        let (toast, window, opacity) =
            Toast::hidden(renderer, slot, placed, scale, says, t, false)?;
        Ok(StagedToast {
            toast,
            area,
            says,
            window,
            opacity,
        })
    }

    /// How long the last show's steps took ([`ShowSteps`]).
    pub fn show_steps(&self) -> ShowSteps {
        self.steps
    }

    /// The toast at `placed` and `scale` saying `says`, its first frame painted and presented
    /// in its hidden window, with the rectangle and opacity its window shows at; `started` is
    /// when its show began. The window is named, placed and given its opacity too when
    /// `put` ([`Host::place`]), else only fitted ([`Host::fit`]).
    #[allow(clippy::too_many_arguments)]
    fn hidden(
        renderer: &Renderer,
        slot: &HostSlot,
        placed: Rect,
        scale: u32,
        says: ToastSays,
        started: Instant,
        put: bool,
    ) -> Result<(Toast, Rect, f32), WinError> {
        let message = ToastMessage {
            kind: says.kind(),
            text: says.text(),
        };
        let hold = message.kind.hold();
        let local = Rect {
            left: 0,
            top: 0,
            right: placed.right - placed.left,
            bottom: placed.bottom - placed.top,
        };
        let animate = animations_enabled();
        let now = Instant::now();
        let first = toast_frame(now, now, hold, animate).unwrap_or(Frame {
            opacity: 1.0,
            offset: 0.0,
            done: true,
        });
        let at = Placement::of(&first, placed.top, scale);
        let dark = is_dark_mode();
        let mut name_buf = Vec::new();
        let name = name_of(says, &mut name_buf);

        let mut host = Host::take_or_new(slot, renderer, |r| {
            Host::new(r, CLASS, name, Some(wndproc), placed, true)
        })?;
        let window = placed.translate(0, at.y - placed.top);
        // On error, dropping `host` destroys the window.
        let surface = if put {
            host.place(window, first.opacity, name, dark)?
        } else {
            host.fit(window, dark)?
        };
        let place_ms = ms_since(started);
        let mut toast = Toast {
            gone: None,
            host: Some(host),
            slot: Rc::clone(slot),
            broken: false,
            layout: toast_layout(local, scale),
            message,
            hold,
            dark,
            surface,
            origin: Point {
                x: placed.left,
                y: placed.top,
            },
            scale,
            placed: at,
            placed_at: now,
            stale: false,
            deferred: 0,
            enter: Phase::enter(&TOAST_MOTION, now),
            leave_at: now + hold,
            replacing: None,
            cut: None,
            animate,
            entrance: animate.then(|| Vec::with_capacity(ENTRANCE_FRAMES)),
            entered: false,
            steps: ShowSteps {
                place_ms,
                ..ShowSteps::default()
            },
        };
        let t = Instant::now();
        // On error, dropping `toast` hides the window and destroys it.
        if let Some(target) = toast.host.as_mut().and_then(Host::target_mut) {
            let _ = target.frame_ready();
        }
        toast.paint()?;
        toast.steps.paint_ms = ms_since(t);
        Ok((toast, window, first.opacity))
    }

    /// Shows the window [`Toast::hidden`] placed.
    fn reveal(self) -> Toast {
        let t = Instant::now();
        if let Some(hwnd) = self.host.as_ref().map(Host::hwnd) {
            transient::show(hwnd);
        }
        self.shown(t)
    }

    /// The window shows since a show that began at `t`.
    fn shown(mut self, t: Instant) -> Toast {
        // Once more at the first frame now that it shows: a flip-model swap chain may show
        // nothing presented while its window was hidden. Not now: a second present in a
        // row would wait for the display to take the first.
        self.stale = true;
        // The motion and the hold count from when the window shows.
        let shown = Instant::now();
        self.enter = Phase::enter(&TOAST_MOTION, shown);
        self.placed_at = shown;
        self.leave_at = shown + entrance_time(self.animate) + self.hold;
        self.steps.show_ms = ms_since(t);
        self
    }

    /// Whether a toast at `placed` (physical pixels) and `scale` may take this one's place
    /// at `now`: its window still shows, on the same monitor, at the same height, centred
    /// on the same point.
    fn takes(&self, placed: Rect, scale: u32, now: Instant) -> bool {
        let width = self.layout.toast.right - self.layout.toast.left;
        let centre = 2 * self.origin.x + width;
        self.host.is_some()
            && self.cut.is_none()
            && scale == self.scale
            && placed.top == self.origin.y
            && (placed.left + placed.right - centre).abs() <= 1
            && self.frame_at(now).is_some()
    }

    /// The toast's frame `now`: its own life, or a leave cut short ([`Cut`]); `None` once
    /// gone.
    fn frame_at(&self, now: Instant) -> Option<Frame> {
        match self.cut {
            Some(cut) => cut_frame(cut, now, self.animate),
            None => toast_frame_at(self.enter, self.leave_at, now, self.animate),
        }
    }

    /// A capture's overlay is about to show over the toast, whose frozen picture leaves it
    /// out: the window is lent to the overlay window of its monitor among `owners` (each
    /// with its monitor's bounds; [`transient::Host::lend`]) to stay above it, and the
    /// toast leaves there over [`crate::QUICK_LEAVE`] on decelerate from where it is, as the
    /// capture bar takes its place. It takes no input anyway. With Windows' "Animation
    /// effects" off it goes at once.
    pub fn cover(&mut self, owners: &[(isize, Rect)]) {
        let Some(host) = self.host.as_ref() else {
            return;
        };
        if !self.animate {
            self.close();
            return;
        }
        if let Some(owner) = transient::owner_for(owners, self.origin) {
            host.lend(owner);
        }
        self.leave_now(true);
        if let Some(g) = self.gone.as_mut() {
            g.cover(owners);
        }
    }

    /// A newer toast shows elsewhere: this one leaves from where it is as at its hold's end
    /// (unless it leaves already), kept by the newer one until it is gone. `None` when it
    /// goes at once (gone already, or no "Animation effects").
    fn leaving(mut self) -> Option<Box<Toast>> {
        // Its own toast it replaced goes now: one leave at a time.
        self.gone = None;
        if self.cut.is_none() {
            self.leave_now(false);
        }
        (self.host.is_some() && self.frame_at(Instant::now()).is_some()).then(|| Box::new(self))
    }

    /// Starts leaving now from the frame last shown, over [`crate::QUICK_LEAVE`] (`quick`) or the
    /// toast's own leave; closes at once when it is gone already.
    fn leave_now(&mut self, quick: bool) {
        let now = Instant::now();
        let Some(f) = self.frame_at(self.placed_at) else {
            self.close();
            return;
        };
        self.cut = Some(Cut {
            start: now,
            from_opacity: f32::from(self.placed.alpha) / 255.0,
            offset: f.offset,
            quick,
        });
    }

    /// Takes the toast's window for a newer one saying `says` at `placed` (see
    /// [`Toast::takes`]): where it is and at its opacity, as its last frame showed them
    /// ([`resumed`]); the content cross-fades and the hold starts again ([`replaced`]).
    fn take_place(&mut self, placed: Rect, scale: u32, says: ToastSays) -> Result<(), WinError> {
        let now = Instant::now();
        // From the frame last shown, not the one due now: that one may be a frame or more
        // ahead (a jump of 9 in alpha).
        let (enter, leave_at) = resumed(self.enter, self.leave_at, self.placed_at, now);
        let at = self.placed;
        let message = ToastMessage {
            kind: says.kind(),
            text: says.text(),
        };
        let hold = message.kind.hold();
        let (enter, leave_at) = replaced(enter, leave_at, now, hold, self.animate);
        let local = Rect {
            left: 0,
            top: 0,
            right: placed.right - placed.left,
            bottom: placed.bottom - placed.top,
        };
        // The old content where it was on the screen, in the window at its new width.
        let old_rect = self.layout.toast.translate(self.origin.x - placed.left, 0);
        self.replacing = self.animate.then(|| Replaced {
            layout: toast_layout(old_rect, scale),
            message: self.message,
            since: now,
        });
        self.layout = toast_layout(local, scale);
        self.message = message;
        self.hold = hold;
        self.enter = enter;
        self.leave_at = leave_at;
        let mut name_buf = Vec::new();
        let name = name_of(says, &mut name_buf);
        let Some(host) = self.host.as_mut() else {
            return Err(WinError::new("toast: no window", -1));
        };
        self.surface = host.place(
            placed.translate(0, at.y - placed.top),
            f32::from(at.alpha) / 255.0,
            name,
            self.dark,
        )?;
        self.origin = Point {
            x: placed.left,
            y: placed.top,
        };
        self.placed_at = now;
        // Now: the window may have taken a new width.
        if let Some(target) = self.host.as_mut().and_then(Host::target_mut) {
            let _ = target.frame_ready();
        }
        self.paint()?;
        Ok(())
    }

    /// While the toast shows, when its hold ends: the owner's loop waits until then
    /// ([`hold_wait_ms`]), with no message to wake it (a toast taken over the Start menu
    /// once stayed until the next capture, the loop asleep).
    pub fn hold_ends_at(&self) -> Option<Instant> {
        self.host
            .as_ref()
            .filter(|_| self.cut.is_none())
            .map(|_| self.leave_at)
    }

    /// Whether the window is still there.
    pub fn is_open(&self) -> bool {
        self.host.is_some()
    }

    /// While the toast moves, has something to repaint or is due to close, the handle to
    /// wait on for its next frame (the frame clock's, asked for its next tick; empty without
    /// one, then wait a short while); `None` while it holds or once it is closed. Wait on it
    /// with the message queue, then call [`Toast::on_frame`].
    pub fn frame_waits(&self) -> Option<transient::FrameWaits> {
        let gone = self.gone.as_ref().is_some_and(|g| g.frame_due());
        (self.frame_due() || gone).then(transient::request_frame)
    }

    /// Whether this toast's own window needs a frame ([`Toast::frame_waits`]).
    fn frame_due(&self) -> bool {
        if self.host.is_none() {
            return false;
        }
        match self.frame_at(Instant::now()) {
            // Gone: the next turn closes the window.
            None => true,
            // Moving, cross-fading, or at rest but not yet shown at rest.
            Some(f) => {
                !f.done
                    || self.stale
                    || self.replacing.is_some()
                    || Placement::of(&f, self.origin.y, self.scale) != self.placed
            }
        }
    }

    /// Makes the next frame when `signalled` is the frame clock's handle from
    /// [`Toast::frame_waits`], or `None` (the wait timed out): fades and moves the window,
    /// and repaints it only if needed. Closes the toast once its leave is over. True on the
    /// frame its entrance comes to rest: [`Toast::entrance_frames`] then holds all of the
    /// entrance's frames, for the owner's log.
    pub fn on_frame(&mut self, signalled: Option<HANDLE>) -> bool {
        if let Some(g) = self.gone.as_mut() {
            g.on_frame(signalled);
            if !g.is_open() {
                self.gone = None;
            }
        }
        let Some(hwnd) = self.host.as_ref().map(Host::hwnd) else {
            return false;
        };
        if !transient::is_frame(signalled) {
            return false;
        }
        let now = Instant::now();
        let Some(f) = self.frame_at(now) else {
            info!("transient: toast gone");
            self.close();
            return false;
        };
        if let Some(r) = &self.replacing {
            // Painted at each frame of the cross-fade, and once more at its end.
            self.stale = true;
            if now.saturating_duration_since(r.since) >= PREVIEW_BLEND {
                self.replacing = None;
            }
        }
        // The motion is the window's opacity and place, which the desktop compositor
        // applies without a new frame of the toast's own. Its frames follow the
        // compositor's clock, shared with the corner card, so both move on the same frames
        // (with its own swap chain's signal, beside the card's entrance, the toast got
        // 5 frames in 244 ms with a gap of 132 ms: log of 2026-11-22).
        let placed = Placement::of(&f, self.origin.y, self.scale);
        transient::apply_placement(hwnd, self.origin.x, self.placed, placed);
        self.placed = placed;
        self.placed_at = now;
        if self.stale {
            let ready = self
                .host
                .as_mut()
                .and_then(Host::target_mut)
                .is_none_or(|t| t.frame_waitable().is_none() || t.frame_ready());
            if should_paint_frame(ready, &mut self.deferred) && self.paint().is_err() {
                self.close();
                return false;
            }
        }
        match &mut self.entrance {
            Some(frames) if !self.entered => {
                frames.push(now);
                self.entered = f.done;
                f.done
            }
            _ => false,
        }
    }

    /// When each frame of the entrance came, so far; all of them once [`Toast::on_frame`]
    /// said the entrance is at rest. Empty with Windows' "Animation effects" off.
    pub fn entrance_frames(&self) -> &[Instant] {
        self.entrance.as_deref().unwrap_or_default()
    }

    /// Paints the toast and shows it. A failure marks the window broken, so it is not kept.
    fn paint(&mut self) -> Result<(), WinError> {
        self.stale = false;
        self.deferred = 0;
        let Some(target) = self.host.as_mut().and_then(Host::target_mut) else {
            return Ok(());
        };
        let view = ToastView {
            layout: &self.layout,
            message: self.message,
            dark: self.dark,
            surface: self.surface,
        };
        let from = self.replacing.as_ref().map(|r| {
            let view = ToastView {
                layout: &r.layout,
                message: r.message,
                ..view
            };
            (view, replace_progress(r.since, Instant::now()))
        });
        let painted = target.begin().and_then(|mut p| {
            // Clear: Windows' material shows through wherever the toast paints nothing.
            p.clear([0, 0, 0, 0]);
            match &from {
                Some((old, t)) => paint_replacing(&mut p, old, &view, *t),
                None => paint_toast(&mut p, &view),
            }
            p.finish()
        });
        let presented = painted.and_then(|()| target.present());
        if presented.is_err() {
            self.broken = true;
        }
        presented
    }

    /// Closes the window: it hides and goes back to its slot for the next toast.
    fn close(&mut self) {
        if let Some(host) = self.host.take() {
            host.put_back(&self.slot, self.broken);
        }
    }
}

impl Drop for Toast {
    fn drop(&mut self) {
        self.close();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = transient::frame_message(hwnd, msg) {
        return r;
    }
    // SAFETY: the default handling, with the message's own arguments.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: transient::Motion = TOAST_MOTION;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The entrance's length: the longer of the drop and the fade in.
    fn entrance() -> Duration {
        M.enter_move.max(M.enter_fade)
    }

    const REST: Frame = Frame {
        opacity: 1.0,
        offset: 0.0,
        done: true,
    };

    #[test]
    fn the_loop_wakes_by_itself_at_the_hold_end() {
        let t0 = Instant::now();
        let leave_at = t0 + ms(1500);
        assert_eq!(hold_wait_ms(leave_at, t0), 1500);
        // A part of a millisecond left rounds up: never a wake just before the leave.
        assert_eq!(
            hold_wait_ms(leave_at, leave_at - Duration::from_micros(200)),
            1
        );
        // At or past it: the loop wakes at once and the frame is due.
        assert_eq!(hold_wait_ms(leave_at, leave_at), 1);
        assert_eq!(hold_wait_ms(leave_at, leave_at + ms(500)), 1);
    }

    #[test]
    fn drops_in_while_fading_then_settles() {
        let t0 = Instant::now();
        let at = |d: Duration| toast_frame(t0, t0 + d, HOLD, true).unwrap();
        // The fade is linear: half way at half its time.
        assert!((at(M.enter_fade / 2).opacity - 0.5).abs() < 0.01);
        assert_eq!(at(M.enter_fade).opacity, 1.0);
        // Decelerate: most of the drop is done in the first third, and it comes from above.
        let third = at(M.enter_move / 3).offset;
        assert!(third > M.enter_offset * 0.25 && third < 0.0, "{third}");
        assert!(!at(M.enter_move - ms(30)).done);
        assert_eq!(at(entrance()), REST);
    }

    #[test]
    fn fades_out_without_moving_then_is_gone() {
        let t0 = Instant::now();
        let leave_at = entrance() + HOLD;
        let at = |d: Duration| toast_frame(t0, t0 + leave_at + d, HOLD, true);
        let start = at(Duration::ZERO).unwrap();
        assert_eq!((start.opacity, start.offset, start.done), (1.0, 0.0, false));
        // Evenly.
        let half = at(M.leave / 2).unwrap();
        assert!((half.opacity - 0.5).abs() < 0.01 && half.offset == 0.0);
        let late = at(M.leave * 9 / 10).unwrap();
        assert!(late.opacity < 0.2 && late.offset == 0.0);
        assert_eq!(at(M.leave), None);
        assert_eq!(at(ms(9000)), None);
    }

    #[test]
    fn each_text_and_scale_is_measured_once() {
        let mut widths = TextWidths::default();
        let mut measured = 0;
        let mut get = |saved: bool, scale, w: f32| {
            widths.get_or_measure(ToastSays::screenshot(saved), scale, || {
                measured += 1;
                Ok(w)
            })
        };
        assert_eq!(get(false, 150, 210.0).ok(), Some(210.0));
        assert_eq!(get(true, 150, 190.0).ok(), Some(190.0));
        // Known: the first width stays, nothing is measured.
        assert_eq!(get(false, 150, 999.0).ok(), Some(210.0));
        assert_eq!(get(true, 150, 999.0).ok(), Some(190.0));
        assert_eq!(get(false, 100, 140.0).ok(), Some(140.0));
        drop(get);
        assert_eq!(measured, 3);
    }

    #[test]
    fn a_failed_measure_is_not_kept() {
        let mut widths = TextWidths::default();
        let failed =
            widths.get_or_measure(ToastSays::Copied, 100, || Err(WinError::new("test", -1)));
        assert!(failed.is_err());
        assert_eq!(
            widths
                .get_or_measure(ToastSays::Copied, 100, || Ok(5.0))
                .ok(),
            Some(5.0)
        );
    }

    #[test]
    fn holds_at_rest_until_the_leave_and_needs_no_frames_meanwhile() {
        // Every frame of the hold is at rest, the same placement: nothing to set, nothing
        // to paint.
        let t0 = Instant::now();
        let frame = |d: Duration| toast_frame(t0, t0 + d, HOLD, true);
        let at = |d: Duration| frame(d).map(|f| Placement::of(&f, 40, 150));
        let rest = at(entrance());
        assert_eq!(rest, Some(Placement { alpha: 255, y: 40 }));
        for d in [
            entrance(),
            entrance() + ms(16),
            entrance() + HOLD / 2,
            entrance() + HOLD - ms(1),
        ] {
            assert_eq!(frame(d), Some(REST));
            assert_eq!(at(d), rest);
        }
    }

    /// A second toast during the first keeps the window's place and
    /// opacity (no second entrance), whether the first is entering, at rest or leaving,
    /// and holds its full time from then.
    #[test]
    fn a_second_toast_during_the_first_keeps_the_window_s_place_and_opacity() {
        let t0 = Instant::now();
        let enter = Phase::enter(&M, t0);
        let leave_at = t0 + entrance() + HOLD;
        let hold = ToastKind::Note.hold();
        let frame = |enter, leave_at, now| toast_frame_at(enter, leave_at, now, true).unwrap();
        for at in [
            M.enter_move / 3,
            entrance() + HOLD / 2,
            entrance() + HOLD + M.leave / 2,
        ] {
            let now = t0 + at;
            let before = frame(enter, leave_at, now);
            let (again, until) = replaced(enter, leave_at, now, hold, true);
            let after = frame(again, until, now);
            assert_eq!(
                Placement::of(&after, 40, 150),
                Placement::of(&before, 40, 150),
                "at {at:?}"
            );
            // The hold starts again: at rest a full hold from now (or from the
            // entrance's end), then the leave.
            let rest = frame(again, until, now + entrance());
            assert_eq!(rest, REST, "at {at:?}");
            assert!(until >= now + hold && until <= now + entrance() + hold);
            assert_eq!(frame(again, until, until - ms(1)), REST);
        }
    }

    /// The takeover goes on from the frame last shown, not from the one due at the take: a
    /// frame later the window would jump (9 in alpha on screen).
    #[test]
    fn a_takeover_keeps_the_frame_last_shown() {
        let t0 = Instant::now();
        let enter = Phase::enter(&M, t0);
        let leave_at = t0 + entrance() + HOLD;
        let hold = ToastKind::Note.hold();
        let frame = |enter, leave_at, now| toast_frame_at(enter, leave_at, now, true).unwrap();
        let place = |f: Frame| Placement::of(&f, 40, 150);
        for shown in [M.enter_fade / 2, entrance() + HOLD + M.leave / 2] {
            let placed_at = t0 + shown;
            let placed = place(frame(enter, leave_at, placed_at));
            let now = placed_at + ms(20);
            // Due now, the window would be elsewhere.
            assert_ne!(place(frame(enter, leave_at, now)), placed, "at {shown:?}");
            let (on, until) = resumed(enter, leave_at, placed_at, now);
            assert_eq!(place(frame(on, until, now)), placed, "at {shown:?}");
            let (again, until) = replaced(on, until, now, hold, true);
            assert_eq!(place(frame(again, until, now)), placed, "at {shown:?}");
            // And it goes on from there to rest.
            assert_eq!(frame(again, until, now + entrance()), REST, "at {shown:?}");
        }
    }

    /// The same with windows: the newer toast has the old one's window, where it was and
    /// at its opacity; dropping it, as a capture's start does, hides it at once.
    #[test]
    #[ignore = "desktop: shows a toast window; run with --ignored when the user is away"]
    fn a_newer_toast_takes_the_window_where_it_is_and_a_capture_clears_it_at_once() {
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        snip_win::set_dpi_awareness().unwrap();
        let renderer = Renderer::new(crate::Backend::Software).unwrap();
        let slot = HostSlot::default();
        let (work, _) = transient::primary_work_area().unwrap();
        let mut first = Toast::show(&renderer, &slot, work, ToastSays::Copied, None).unwrap();
        let hwnd = first.host.as_ref().unwrap().hwnd();
        let until = Instant::now() + ms(100);
        while Instant::now() < until {
            if first.frame_waits().is_some() {
                first.on_frame(None);
            }
            std::thread::sleep(ms(5));
        }
        let before = (first.placed, first.origin.y);
        let second = Toast::show(
            &renderer,
            &slot,
            work,
            ToastSays::CopiedAndSaved,
            Some(first),
        )
        .unwrap();
        assert_eq!(second.host.as_ref().map(Host::hwnd), Some(hwnd));
        assert_eq!((second.placed, second.origin.y), before);
        assert!(second.replacing.is_some());
        drop(second);
        // SAFETY: plain query of our own window.
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
    }

    #[test]
    fn no_motion_with_animation_effects_off() {
        let t0 = Instant::now();
        let at = |d: Duration| toast_frame(t0, t0 + d, HOLD, false);
        assert_eq!(at(Duration::ZERO), Some(REST));
        assert_eq!(at(HOLD - ms(1)), Some(REST));
        assert_eq!(at(HOLD), None);
    }

    /// Under a capture's overlay the toast leaves over 83 ms on decelerate from where it was,
    /// without moving: mostly gone in its first half; at once without "Animation effects".
    #[test]
    fn a_covered_toast_leaves_quickly_from_where_it_was() {
        let t0 = Instant::now();
        let cut = Cut {
            start: t0,
            from_opacity: 0.6,
            offset: -3.0,
            quick: true,
        };
        let first = cut_frame(cut, t0, true).unwrap();
        assert_eq!((first.opacity, first.offset), (0.6, -3.0));
        let half = cut_frame(cut, t0 + crate::QUICK_LEAVE / 2, true).unwrap();
        assert!(half.opacity < 0.3 * 0.6, "{}", half.opacity);
        assert_eq!(half.offset, -3.0);
        assert_eq!(cut_frame(cut, t0 + crate::QUICK_LEAVE, true), None);
        assert_eq!(cut_frame(cut, t0, false), None);
        // Its own leave, evenly over 167 ms.
        let own = Cut {
            quick: false,
            ..cut
        };
        let half = cut_frame(own, t0 + M.leave / 2, true).unwrap();
        assert!((half.opacity - 0.3).abs() < 0.01, "{}", half.opacity);
        assert_eq!(cut_frame(own, t0 + M.leave, true), None);
    }

    /// A toast at rest on a hidden window, never shown (with no "Animation effects" when
    /// `animate` is false).
    fn hidden_toast(renderer: &Renderer, animate: bool) -> Toast {
        let rect = Rect {
            left: 0,
            top: 0,
            right: 300,
            bottom: 48,
        };
        let host = Host::new(renderer, CLASS, NAME, Some(wndproc), rect, true).unwrap();
        let now = Instant::now();
        Toast {
            host: Some(host),
            slot: HostSlot::default(),
            broken: false,
            layout: toast_layout(rect, 100),
            message: ToastMessage {
                kind: ToastKind::Done,
                text: "Copied",
            },
            hold: HOLD,
            dark: false,
            surface: Surface::Solid,
            origin: Point { x: 0, y: 0 },
            scale: 100,
            placed: Placement { alpha: 255, y: 0 },
            placed_at: now,
            stale: false,
            deferred: 0,
            enter: Phase::enter(&M, now.checked_sub(Duration::from_secs(1)).unwrap()),
            leave_at: now + HOLD,
            replacing: None,
            cut: None,
            gone: None,
            animate,
            entrance: None,
            entered: true,
            steps: ShowSteps::default(),
        }
    }

    /// A staged toast is painted with its window still hidden and not yet placed or named
    /// (no window call), for the area and text it was staged for only; dropped unshown, its
    /// window goes back to the slot, hidden.
    #[test]
    fn a_staged_toast_is_painted_hidden_and_makes_no_window_call() {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};
        let renderer = Renderer::new(crate::Backend::Software).unwrap();
        let slot = HostSlot::default();
        let (work, _) = transient::primary_work_area().unwrap();
        Toast::prepare(&renderer, &slot).unwrap();
        let hwnd = slot.borrow().as_ref().map(Host::hwnd).unwrap();
        let rect = || {
            let mut r = windows::Win32::Foundation::RECT::default();
            // SAFETY: our own window; `r` is a live local.
            unsafe { GetWindowRect(hwnd, &mut r) }.unwrap();
            r
        };
        // Somewhere else than the toast goes, as after a toast on another monitor.
        let away = work.translate(0, 40);
        slot.borrow().as_ref().unwrap().put(away, None, NAME, false);
        let before = rect();
        let staged = Toast::stage(&renderer, &slot, work, ToastSays::Copied).unwrap();
        assert!(slot.borrow().is_none(), "the staged toast holds the window");
        assert_eq!(rect(), before, "staging moves no window");
        // SAFETY: plain query of our own window.
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        assert!(staged.is_for(work, ToastSays::Copied));
        assert!(!staged.is_for(work, ToastSays::CopiedAndSaved));
        assert!(!staged.is_for(work.translate(1, 0), ToastSays::Copied));
        assert_eq!(staged.toast.show_steps().show_ms, 0.0);
        let window = staged.window;
        assert_eq!(window.left, staged.toast.origin.x);
        drop(staged);
        assert!(slot.borrow().is_some(), "back in the slot");
        // SAFETY: as above.
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
    }

    /// By hand (release, hardware, `SNIP_TEST_STAGE_ROUNDS=<n>`): how much a staging slows
    /// another thread's window calls, standing in for the clipboard's thread (whose calls
    /// take the window manager's lock as these do; the clipboard itself is never touched):
    /// that thread renames and raises a hidden window of its own in a loop for as long as
    /// one staging runs, with the window calls in the staging (`put`, as on 2026-12-11) or
    /// without them (`fit`), and alone (`idle`, a fixed 1.5 ms). Prints the medians of its
    /// time per round of calls and of the staging's own time.
    #[test]
    #[ignore = "by hand: timing; run with --ignored"]
    fn staging_and_another_thread_s_window_calls() {
        use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
        use std::sync::{Arc, Barrier};
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, SetWindowTextW,
        };
        let rounds: usize = std::env::var("SNIP_TEST_STAGE_ROUNDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5);
        snip_win::set_dpi_awareness().unwrap();
        let renderer = Renderer::new(crate::Backend::Hardware).unwrap();
        let slot = HostSlot::default();
        let (work, _) = transient::primary_work_area().unwrap();
        Toast::prepare(&renderer, &slot).unwrap();
        // 0 idle, 1 put, 2 fit; 3 ends the other thread.
        let mode = Arc::new(AtomicU8::new(0));
        let running = Arc::new(AtomicBool::new(false));
        let start = Arc::new(Barrier::new(2));
        let done = Arc::new(Barrier::new(2));
        let other = {
            let (running, start, done, mode) = (
                Arc::clone(&running),
                Arc::clone(&start),
                Arc::clone(&done),
                Arc::clone(&mode),
            );
            std::thread::spawn(move || {
                let rect = Rect {
                    left: 0,
                    top: 0,
                    right: 200,
                    bottom: 40,
                };
                let hwnd = transient::create_window(
                    w!("SnipTestOtherThread"),
                    w!("other"),
                    Some(wndproc),
                    rect,
                    0.0,
                )
                .unwrap();
                let mut per_call = Vec::new();
                loop {
                    start.wait();
                    if mode.load(Ordering::SeqCst) == 3 {
                        break;
                    }
                    let t = Instant::now();
                    let mut n = 0u32;
                    while running.load(Ordering::SeqCst) || n == 0 {
                        // SAFETY: our own hidden window, on this thread; plain values.
                        unsafe {
                            let _ = SetWindowTextW(hwnd, w!("other"));
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }
                        n += 1;
                    }
                    per_call.push(t.elapsed().as_secs_f64() * 1e6 / f64::from(n));
                    done.wait();
                }
                per_call
            })
        };
        let mut staging = [Vec::new(), Vec::new(), Vec::new()];
        for _ in 0..rounds {
            for m in [0u8, 1, 2] {
                mode.store(m, Ordering::SeqCst);
                running.store(true, Ordering::SeqCst);
                start.wait();
                let t = Instant::now();
                let made = match m {
                    0 => {
                        while t.elapsed() < Duration::from_micros(1500) {}
                        None
                    }
                    put => {
                        let (placed, scale) =
                            toast_place(&renderer, work, ToastSays::Copied).unwrap();
                        Some(
                            Toast::hidden(
                                &renderer,
                                &slot,
                                placed,
                                scale,
                                ToastSays::Copied,
                                t,
                                put == 1,
                            )
                            .unwrap(),
                        )
                    }
                };
                staging[usize::from(m)].push(t.elapsed().as_secs_f64() * 1000.0);
                running.store(false, Ordering::SeqCst);
                done.wait();
                drop(made);
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        mode.store(3, Ordering::SeqCst);
        start.wait();
        let per_call = other.join().unwrap();
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let of = |m: usize| {
            per_call
                .iter()
                .skip(m)
                .step_by(3)
                .copied()
                .collect::<Vec<_>>()
        };
        let [idle, put, fit] = staging;
        eprintln!(
            "other thread us per round of calls: idle={:.1} put={:.1} fit={:.1}; staging ms: \
             put={:.3} fit={:.3} (idle {:.3}) rounds={rounds}",
            median(of(0)),
            median(of(1)),
            median(of(2)),
            median(put),
            median(fit),
            median(idle),
        );
    }

    /// A toast replaced by one on another monitor leaves as at its hold's end, from where it
    /// is, kept by the newer one until it is gone; without "Animation effects" it goes at once.
    #[test]
    fn a_toast_replaced_on_another_monitor_leaves_as_usual() {
        let renderer = Renderer::new(crate::Backend::Software).unwrap();
        let gone = hidden_toast(&renderer, true).leaving().expect("it leaves");
        let cut = gone.cut.expect("from now");
        assert!(!cut.quick, "its own leave");
        assert_eq!(cut.from_opacity, 1.0);
        let mut newer = hidden_toast(&renderer, true);
        assert!(newer.frame_waits().is_none(), "at rest");
        newer.gone = Some(gone);
        assert!(
            newer.frame_waits().is_some(),
            "the old one's leave needs frames"
        );
        newer.on_frame(None);
        assert!(newer.gone.is_some(), "still leaving");
        if let Some(g) = newer.gone.as_mut() {
            g.cut = Some(Cut {
                start: cut.start.checked_sub(M.leave).unwrap(),
                ..cut
            });
        }
        newer.on_frame(None);
        assert!(newer.gone.is_none(), "gone after its leave");
        assert!(newer.is_open());
        assert!(hidden_toast(&renderer, false).leaving().is_none());
    }

    #[test]
    fn frame_defer_cap_prevents_stalling_on_unready_swap_chain() {
        let mut deferred = 0;
        assert!(!should_paint_frame(false, &mut deferred));
        assert_eq!(deferred, 1);
        assert!(!should_paint_frame(false, &mut deferred));
        assert_eq!(deferred, 2);
        assert!(should_paint_frame(false, &mut deferred));
        assert_eq!(deferred, 0);
        assert!(!should_paint_frame(false, &mut deferred));
        assert!(should_paint_frame(true, &mut deferred));
        assert_eq!(deferred, 0);
    }
}
