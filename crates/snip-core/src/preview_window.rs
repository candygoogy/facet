//! The corner card window.
//!
//! A topmost transient window ([`snip_render::window::transient`]) at the bottom right of
//! the primary monitor's work area. Showing it leaves keyboard focus alone. Only an
//! explicit context menu asks for the foreground, for keyboard navigation.
//! It rises 12 DIPs over 250 ms on decelerate while fading in over 167 ms, as the toast
//! enters ([`snip_render::window::transient::CARD_MOTION`]), stays `seconds` and for as
//! long as the pointer is over it, then fades out while dropping 8 DIPs over 167 ms.
//! Share pauses the stay until the picker closes. Any other click
//! reports its action at once and plays the same leave, the pointer going through the card
//! meanwhile ([`clicked`]). With Windows' "Animation effects" off it appears and goes at once.
//!
//! Its content is painted once when it shows, again when the picture arrives and on hover
//! and press (its buttons blend over 83 ms, [`PreviewLooks`]), each time at the next frame;
//! its motion only fades and moves the window ([`transient::Placement`]).
//!
//! A capture's overlay about to show over the card takes its window above its own and has
//! the card leave there ([`Preview::cover`]): the overlay's frozen picture leaves it out, so
//! it would vanish under the overlay's first frame.
//!
//! A newer card takes the place of one still showing ([`Preview::show`] with the old one):
//! the window stays where it is (its bottom edge, should its height change), at the opacity
//! it has, with no second entrance; once the new picture is made the content cross-fades
//! over 83 ms on decelerate, and the stay starts again (PrtScn's card too). A card that is
//! leaving (clicked, or lent to a capture's overlay) is not taken: it plays its leave to the
//! end under the new card, which enters in another window. While it moves or has something to repaint,
//! [`Preview::frame_waits`] gives the compositor clock's handle ([`transient::FrameClock`])
//! for the owner's message loop to wait on, and [`Preview::on_frame`] makes the frame. It
//! lives on the thread that made it, which must run a message loop.
//!
//! The picture is cut and scaled from the capture on a worker thread ([`cover`] reads every
//! pixel of a 4K capture), so showing the card does not hold up the toast's animation; it
//! appears a few frames into the entrance, while the card is still nearly transparent, and
//! fades in over 83 ms on decelerate as a newer card's content does, should it come late.
//!
//! A screen recording's card ([`Preview::show_clip`]) is the same window with
//! the recording layout; its picture is the helper's thumbnail, read from its PNG file and
//! decoded on the same worker thread.
//!
//! Its window is made once ([`Preview::prepare`]) and waits hidden in a [`HostSlot`]
//! between two cards: making it on the spot stalled the overlay's exit fade.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, Point, Rect, Size};
use snip_render::contrast::accent_for_theme as accent_color_for_theme;
use snip_render::{
    Appearing, Image, PREVIEW_BLEND, PreviewAction, PreviewLayout, PreviewLooks, PreviewNote,
    PreviewView, Renderer, Surface, TIP, Tooltip, cover, fit_clip_lines, paint_preview,
    paint_preview_picture_in, paint_preview_replacing, paint_tooltip, preview_announcement,
    preview_layout, preview_rect, replace_progress, tallest_preview_rect, tooltip_above,
};
use snip_win::announce::{self, Description, Urgency};
use snip_win::{WinError, animations_enabled, is_dark_mode};
use tracing::warn;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::{ROLE_SYSTEM_CLIENT, ROLE_SYSTEM_PUSHBUTTON};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, EVENT_OBJECT_NAMECHANGE, GWLP_USERDATA, GetWindowLongPtrW, KillTimer, SetTimer,
    SetWindowLongPtrW, WM_DESTROY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY,
    WM_PAINT, WM_SETTINGCHANGE, WM_TIMER,
};
use windows::core::{PCWSTR, w};

use crate::frame_pacing::{FramePacing, log_entrance};
use crate::win_input::client_point;
use snip_render::window::transient::{self, CARD_MOTION, Frame, Host, HostSlot, Phase, Placement};

/// The window class.
const CLASS: PCWSTR = w!("snip.preview");
/// The window's name, read by Narrator: the notification picture's description.
const NAME: PCWSTR = w!("Captured screen area");
/// The name of a recording's card.
const CLIP_NAME: PCWSTR = w!("Screen recording");

mod sharing;

/// The state the window procedure changes.
struct Inner {
    /// The window and its swap chain, until the card ends and gives them back.
    host: Option<Host>,
    /// Painting failed: the window is destroyed rather than kept.
    broken: bool,
    thumb: Option<Image>,
    /// The picture on its way from the worker thread, then made into `thumb` at a frame.
    coming: Option<Receiver<Bitmap>>,
    arrived: Option<Bitmap>,
    /// When the picture from the worker was made, while it fades in ([`PREVIEW_BLEND`]).
    picture_since: Option<Instant>,
    /// The content must be painted again, at the next frame.
    stale: bool,
    /// Consecutive compositor ticks where painting was deferred waiting for the swap chain;
    /// capped at [`MAX_FRAME_DEFERS`] so hidden/occluded windows never stall or spin at 240 Hz.
    deferred: u8,
    /// In client coordinates.
    layout: PreviewLayout,
    note: PreviewNote,
    auto_save: bool,
    dark: bool,
    accent: [u8; 4],
    surface: Surface,
    /// Top-left of the window at rest, on the virtual desktop, and the scale there.
    origin: Point,
    scale: u32,
    /// The current downward offset from `origin` in DIPs, and opacity: where a turn of the
    /// motion starts from.
    offset: f32,
    opacity: f32,
    /// What the window shows now.
    placed: Placement,
    phase: Phase,
    animate: bool,
    stay: Duration,
    /// The pointer is over the window, and `TrackMouseEvent` will tell when it leaves.
    hovered: bool,
    /// What a click under the pointer would do.
    hover: Option<PreviewAction>,
    /// What the left button went down on.
    pressed: Option<PreviewAction>,
    /// The buttons' looks blending into hover and press, and back.
    looks: PreviewLooks,
    /// A blend of the looks runs (or has just ended and needs its last paint).
    looks_moving: bool,
    /// The card this one took the place of, while its content cross-fades out.
    replacing: Option<Replaced>,
    /// The entrance's frames, logged once it is at rest; `None` once logged.
    pacing: Option<FramePacing>,
    /// What Narrator has been told about this card.
    voice: CardVoice,
    /// The icon button's tooltip.
    tip: CardTip,
    /// The pointer goes through the window for its leave ([`leave_now`]); taken back when
    /// the card lets the window go.
    through: bool,
}

/// The tooltip of the icon button the pointer rests on (Share or Folder on a recording): it
/// shows after Windows' hover time, fades in and out ([`TIP`]), and goes on leaving the
/// button or on a press.
struct CardTip {
    /// The button the pointer rests on, waiting for the hover time or showing its tip.
    on: Option<PreviewAction>,
    /// The tooltip shown.
    shown: Option<Tooltip>,
    motion: Appearing<Tooltip>,
    /// Its fade runs (or has just ended and needs its last paint).
    moving: bool,
}

impl CardTip {
    fn new(animate: bool) -> CardTip {
        CardTip {
            on: None,
            shown: None,
            motion: Appearing::new(TIP, animate, |_, _| true),
            moving: false,
        }
    }
}

/// What Narrator has been told about one card: its lines when it appeared (once), and
/// which button the pointer is over. The card never takes the keyboard, so its buttons are named as the pointer reaches them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct CardVoice {
    /// The card's lines have been said.
    told: bool,
    /// The button under the pointer, by name; `None` for the card itself.
    over: Option<&'static str>,
}

impl CardVoice {
    /// The card shows: whether its lines are to be said now (only the first time).
    fn appear(&mut self) -> bool {
        !std::mem::replace(&mut self.told, true)
    }

    /// The pointer is over the button named `name` (`None`: the card itself, or gone):
    /// whether that is news.
    fn hover(&mut self, name: Option<&'static str>) -> bool {
        std::mem::replace(&mut self.over, name) != name
    }
}

/// The content of a card a newer one took the place of, cross-fading out.
struct Replaced {
    layout: PreviewLayout,
    note: PreviewNote,
    auto_save: bool,
    thumb: Option<Image>,
    dark: bool,
    accent: [u8; 4],
    /// How far down its content sits in the window now, in pixels: the window keeps its
    /// bottom edge when the new card is taller or shorter.
    dy: f32,
    /// When the cross-fade began: once the new picture was made (`None` until then).
    since: Option<Instant>,
}

/// What a card hands to a newer one that takes its place ([`Preview::give_up`]).
struct Carry {
    host: Host,
    /// The top of the old card at rest, physical pixels.
    top: i32,
    offset: f32,
    opacity: f32,
    phase: Phase,
    hovered: bool,
    old: Replaced,
}

/// A queued timer message survives KillTimer, even when the window
/// has been handed to another card. Give each wait on this thread
/// a fresh id. Zero means that nothing is pending.
#[derive(Default)]
struct CardTimer {
    suspended: Cell<bool>,
    id: Cell<usize>,
    /// Only a refused Windows timer needs the frame clock.
    fallback: Cell<Option<Instant>>,
}

impl CardTimer {
    fn reserve(&self) -> usize {
        thread_local! {
            static NEXT: Cell<usize> = const { Cell::new(2) };
        }
        let id = NEXT.with(|next| {
            let id = next.get();
            next.set(id.wrapping_add(1).max(2));
            id
        });
        self.id.set(id);
        id
    }

    fn matches(&self, id: usize) -> bool {
        id != 0 && self.id.get() == id
    }

    fn start(&self, hwnd: HWND, ms: u32) {
        self.cancel(hwnd);
        if self.suspended.get() {
            return;
        }
        let id = self.reserve();
        // SAFETY: this card's window on its owning thread.
        if unsafe { SetTimer(Some(hwnd), id, ms, None) } == 0 {
            self.fallback
                .set(Some(Instant::now() + Duration::from_millis(u64::from(ms))));
        }
    }

    fn fallback_due(&self, now: impl FnOnce() -> Instant) -> Option<usize> {
        let until = self.fallback.get()?;
        (now() >= until).then(|| self.id.get())
    }

    fn cancel(&self, hwnd: HWND) {
        let id = self.id.take();
        if self.fallback.take().is_none() && id != 0 {
            // SAFETY: our window and the id last reserved for it.
            let _ = unsafe { KillTimer(Some(hwnd), id) };
        }
    }
}

/// Shared between the [`Preview`] handle and the window procedure.
struct Shared {
    share: RefCell<Option<snip_win::share::Job>>,
    inner: RefCell<Inner>,
    stay_timer: CardTimer,
    tip_timer: CardTimer,
    on_action: Box<dyn Fn(PreviewAction)>,
    /// Where the window goes back when the card ends.
    slot: HostSlot,
    /// The window, until the card ends.
    hwnd: Cell<Option<HWND>>,
    /// A terminal action has been reported or the handle was dropped. A
    /// card clicked keeps its window for its leave meanwhile ([`clicked`]).
    done: Cell<bool>,
}

/// The corner card. Dropping it closes the window at once without reporting an action.
///
/// It belongs to the thread that showed it, which must run a message loop and, while
/// [`Preview::frame_waits`] gives `Some`, call [`Preview::on_frame`].
pub struct Preview {
    shared: Rc<Shared>,
    /// Dropping an unseen card leaves its recording available for the next start.
    first_visible: Cell<Option<Sender<()>>>,
    /// The card this one took the place of while it was leaving (clicked, or lent to a
    /// capture's overlay), kept until its leave ends ([`Preview::show`]).
    gone: RefCell<Option<Box<Preview>>>,
}

impl Preview {
    /// Makes the card's window, hidden, where a card goes on the primary monitor, and
    /// leaves it in `slot` for [`Preview::show`].
    pub(crate) fn prepare(renderer: &Renderer, slot: &HostSlot) -> Result<(), WinError> {
        if slot.borrow().is_some() {
            return Ok(());
        }
        let (work, scale) = transient::primary_work_area()?;
        // The tallest card, so no card needs its buffers resized.
        let card = tallest_preview_rect(work, scale);
        let host = Host::new(renderer, CLASS, NAME, Some(wndproc), card, false)?;
        *slot.borrow_mut() = Some(host);
        Ok(())
    }

    /// Shows the card of `thumb` (cut and scaled to fill its picture) with `note`, on the
    /// primary monitor, for `seconds` plus the time the pointer is over it. `auto_save`
    /// tells whether auto-save was on for this capture.
    ///
    /// `on_action` is called exactly once, on this thread: with the action of a click (the
    /// close button gives `Dismissed`) at once, the card then leaving, or with `Dismissed`
    /// once the card has left after its stay. "Mark up" and a click on the rest of the card
    /// give `Open`. `renderer` makes the window's target; the
    /// card does not keep it ([`Preview::on_frame`] lends it again for the picture). The
    /// window is the one waiting in `slot`, or a new one; it goes back there when the card
    /// ends.
    ///
    /// `old`, a card still showing, gives up its place: the new card takes its window where
    /// it is, without a second entrance (see the module's documentation). One that is
    /// leaving plays its leave to the end, under the new card.
    #[allow(clippy::too_many_arguments, reason = "one card's full description")]
    pub(crate) fn show(
        renderer: &Renderer,
        slot: &HostSlot,
        thumb: crate::notify::Picture,
        note: PreviewNote,
        auto_save: bool,
        seconds: u8,
        on_action: impl Fn(PreviewAction) + 'static,
        old: Option<Preview>,
    ) -> Result<Preview, WinError> {
        let card = Card {
            #[cfg(test)]
            hidden: false,
            note,
            auto_save,
            name: NAME,
        };
        Self::show_card(
            renderer,
            slot,
            Picture::Capture(thumb),
            card,
            seconds,
            Box::new(on_action),
            old,
        )
    }

    /// Shows a screen recording's card as [`Preview::show`] does a capture's:
    /// `note` is [`PreviewNote::ClipSaved`] (with a warning or not), with the helper's thumbnail `thumbnail` (a PNG
    /// Core asked for; none, or one that cannot be read, leaves the picture empty), or
    /// [`PreviewNote::ClipMessage`], which has no picture. `auto_save` off says the clip was
    /// copied rather than saved. `on_action` gets `Open` (the button or the card), `Copy`,
    /// `Folder` or `Dismissed`. `old` gives up its place as for [`Preview::show`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn show_clip(
        renderer: &Renderer,
        slot: &HostSlot,
        mut note: PreviewNote,
        thumbnail: Option<PathBuf>,
        auto_save: bool,
        seconds: u8,
        on_action: impl Fn(PreviewAction) + 'static,
        old: Option<Preview>,
    ) -> Result<Preview, WinError> {
        // A message's lines measured at the card's scale; else the estimate stands.
        if let Ok((_, scale)) = transient::primary_work_area()
            && let Err(e) = fit_clip_lines(renderer, &mut note, scale)
        {
            warn!("preview: the message's lines are not measured: {e}");
        }
        let picture = match thumbnail {
            Some(path) if matches!(note, PreviewNote::ClipSaved { .. }) => Picture::Png(path),
            _ => Picture::None,
        };
        let card = Card {
            #[cfg(test)]
            hidden: false,
            note,
            auto_save,
            name: CLIP_NAME,
        };
        Self::show_card(
            renderer,
            slot,
            picture,
            card,
            seconds,
            Box::new(on_action),
            old,
        )
    }

    fn show_card(
        renderer: &Renderer,
        slot: &HostSlot,
        picture: Picture,
        card_of: Card,
        seconds: u8,
        on_action: Box<dyn Fn(PreviewAction)>,
        old: Option<Preview>,
    ) -> Result<Preview, WinError> {
        let Card {
            #[cfg(test)]
            hidden,
            note,
            auto_save,
            name,
        } = card_of;
        #[cfg(not(test))]
        let hidden = false;
        let (work, scale) = transient::primary_work_area()?;
        let card = preview_rect(work, scale, &note);
        let local = Rect {
            left: 0,
            top: 0,
            right: card.right - card.left,
            bottom: card.bottom - card.top,
        };
        let layout = preview_layout(local, scale, &note);
        let animate = !hidden && animations_enabled();
        let (carry, gone) = hand_over(old, scale);
        // Without an entrance there are no nearly transparent frames to hide the picture's
        // arrival in: make it now.
        let room = layout.media.size();
        let (image, coming) = match picture {
            Picture::None => (None, None),
            Picture::Capture(crate::notify::Picture::Decode(_)) => {
                (None, Some(picture_later(picture, room)))
            }
            _ if animate => (None, Some(picture_later(picture, room))),
            _ => (image_of(renderer, &picture.make(room))?, None),
        };
        let now = Instant::now();
        let dark = is_dark_mode();
        if let Some(carry) = carry {
            let state = Fresh {
                thumb: image,
                coming,
                layout,
                note,
                auto_save,
                dark,
                stay: Duration::from_secs(u64::from(seconds)),
            };
            let preview =
                Self::take_place(carry, state, card, scale, name, animate, slot, on_action)?;
            *preview.gone.borrow_mut() = gone;
            return Ok(preview);
        }
        let phase = Phase::enter(&CARD_MOTION, now);
        let first = transient::frame(&CARD_MOTION, phase, now, animate);
        let placed = Placement::of(&first, card.top, scale);

        let mut host = Host::take_or_new(slot, renderer, |r| {
            Host::new(r, CLASS, NAME, Some(wndproc), card, false)
        })?;
        // On error, dropping `host` destroys the window.
        let surface = host.place(
            card.translate(0, placed.y - card.top),
            first.opacity,
            name,
            dark,
        )?;
        let hwnd = host.hwnd();
        let shared = Rc::new(Shared {
            share: RefCell::default(),
            stay_timer: CardTimer::default(),
            tip_timer: CardTimer::default(),
            inner: RefCell::new(Inner {
                host: Some(host),
                broken: false,
                thumb: image,
                coming,
                arrived: None,
                picture_since: None,
                stale: false,
                deferred: 0,
                layout,
                note,
                auto_save,
                dark,
                accent: accent_color_for_theme(dark),
                surface,
                origin: Point {
                    x: card.left,
                    y: card.top,
                },
                scale,
                offset: first.offset,
                opacity: first.opacity,
                placed,
                phase,
                animate,
                stay: Duration::from_secs(u64::from(seconds)),
                hovered: false,
                hover: None,
                pressed: None,
                looks: PreviewLooks::default(),
                looks_moving: false,
                replacing: None,
                pacing: animate.then(FramePacing::default),
                voice: CardVoice::default(),
                tip: CardTip::new(animate),
                through: false,
            }),
            on_action,
            slot: Rc::clone(slot),
            hwnd: Cell::new(Some(hwnd)),
            done: Cell::new(false),
        });
        // The window holds one reference from here until the card ends ([`detach`]).
        let raw = Rc::into_raw(Rc::clone(&shared));
        // SAFETY: our window, on this thread; `raw` stays valid until `detach` (or, should
        // the window be destroyed first, WM_NCDESTROY) takes it back.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) };
        let preview = Preview {
            shared,
            first_visible: Cell::new(None),
            gone: RefCell::new(gone),
        };

        if let Ok(mut inner) = preview.shared.inner.try_borrow_mut() {
            if let Some(target) = inner.host.as_mut().and_then(Host::target_mut) {
                let _ = target.frame_ready();
            }
            // On error, dropping `preview` hides the window and destroys it.
            paint(&mut inner)?;
        }
        if !hidden {
            transient::show(hwnd);
        }
        if let Ok(mut inner) = preview.shared.inner.try_borrow_mut() {
            // Once more at the first frame now that it shows: a flip-model swap chain may
            // show nothing presented while its window was hidden. Not now: a second present
            // in a row would wait for the display to take the first.
            inner.stale = true;
            if inner.phase.moving() {
                // The entrance counts from when the window shows.
                inner.phase = Phase::enter(&CARD_MOTION, Instant::now());
            }
            if !hidden {
                speak_appearance(&mut inner, hwnd);
            }
        }
        Ok(preview)
    }

    /// The newer card's side of taking the place of `carry`'s: the window where it is, at
    /// its opacity, its motion going on (a leave comes back); the old content cross-fades
    /// out once the new picture is made; the stay starts again.
    #[allow(clippy::too_many_arguments, reason = "one card's full description")]
    fn take_place(
        carry: Carry,
        fresh: Fresh,
        card: Rect,
        scale: u32,
        name: PCWSTR,
        animate: bool,
        slot: &HostSlot,
        on_action: Box<dyn Fn(PreviewAction)>,
    ) -> Result<Preview, WinError> {
        let Carry {
            mut host,
            top,
            offset,
            opacity,
            phase,
            hovered,
            mut old,
        } = carry;
        let now = Instant::now();
        let phase = match phase {
            _ if !animate => Phase::Shown,
            Phase::Leaving { .. } => Phase::Entering {
                start: now,
                from_opacity: opacity,
                from_offset: offset,
            },
            p => p,
        };
        // With effects off there is no next frame to finish a partial entrance or leave.
        let (opacity, offset) = if animate {
            (opacity, offset)
        } else {
            (1.0, 0.0)
        };
        let f = Frame {
            opacity,
            offset,
            done: false,
        };
        let placed = Placement::of(&f, card.top, scale);
        // On error, dropping `host` destroys the window.
        let surface = host.place(
            card.translate(0, placed.y - card.top),
            opacity,
            name,
            fresh.dark,
        )?;
        let hwnd = host.hwnd();
        old.dy += (top - card.top) as f32;
        let shared = Rc::new(Shared {
            share: RefCell::default(),
            stay_timer: CardTimer::default(),
            tip_timer: CardTimer::default(),
            inner: RefCell::new(Inner {
                host: Some(host),
                broken: false,
                thumb: fresh.thumb,
                coming: fresh.coming,
                arrived: None,
                picture_since: None,
                stale: false,
                deferred: 0,
                layout: fresh.layout,
                note: fresh.note,
                auto_save: fresh.auto_save,
                dark: fresh.dark,
                accent: accent_color_for_theme(fresh.dark),
                surface,
                origin: Point {
                    x: card.left,
                    y: card.top,
                },
                scale,
                offset,
                opacity,
                placed,
                phase,
                animate,
                stay: fresh.stay,
                hovered,
                hover: None,
                pressed: None,
                looks: PreviewLooks::default(),
                looks_moving: false,
                replacing: animate.then_some(old),
                pacing: None,
                voice: CardVoice::default(),
                tip: CardTip::new(animate),
                through: false,
            }),
            on_action,
            slot: Rc::clone(slot),
            hwnd: Cell::new(Some(hwnd)),
            done: Cell::new(false),
        });
        // As in `show_card`: the window holds one reference until the card ends.
        let raw = Rc::into_raw(Rc::clone(&shared));
        // SAFETY: our window, on this thread; `raw` stays valid until `detach` (or
        // WM_NCDESTROY) takes it back. The old card cleared its own pointer first.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) };
        let preview = Preview::of(shared);
        if let Ok(mut inner) = preview.shared.inner.try_borrow_mut() {
            if let Some(target) = inner.host.as_mut().and_then(Host::target_mut) {
                let _ = target.frame_ready();
            }
            // Now, as the window may have taken a new height: the old content over the new
            // card's surface. On error, dropping `preview` hides the window and destroys it.
            paint(&mut inner)?;
            if inner.phase == Phase::Shown {
                // The full stay again from now (none while the pointer is over the card).
                start_stay(&inner, hwnd, &preview.shared.stay_timer);
            }
            // A newer card: its own lines, once.
            speak_appearance(&mut inner, hwnd);
        }
        Ok(preview)
    }

    /// Gives this card's window up to a newer card at `scale`, without hiding it: where it
    /// is, its motion, and its content for the cross-fade. `None` (and the card goes at
    /// once) when it has ended, is going, or the scale changed.
    fn give_up(self, scale: u32) -> Option<Carry> {
        if self.shared.done.get() {
            return None;
        }
        self.shared.hwnd.get()?;
        let (top, offset, opacity, phase, hovered, old) = {
            let mut inner = self.shared.inner.try_borrow_mut().ok()?;
            let gone = matches!(inner.phase, Phase::Leaving { .. })
                && transient::frame(&CARD_MOTION, inner.phase, Instant::now(), inner.animate).done;
            if gone || inner.scale != scale || inner.host.is_none() || inner.broken {
                return None;
            }
            // Until the blend begins only the previous card has been painted. Another
            // capture in that interval must carry it on, including its vertical offset.
            let old = inner
                .replacing
                .take()
                .filter(|r| r.since.is_none())
                .unwrap_or_else(|| Replaced {
                    layout: inner.layout.clone(),
                    note: inner.note.clone(),
                    auto_save: inner.auto_save,
                    thumb: inner.thumb.take(),
                    dark: inner.dark,
                    accent: inner.accent,
                    dy: 0.0,
                    since: None,
                });
            (
                inner.origin.y,
                inner.offset,
                inner.opacity,
                inner.phase,
                inner.hovered,
                old,
            )
        };
        self.shared.done.set(true);
        let (host, _) = release(&self.shared)?;
        Some(Carry {
            host,
            top,
            offset,
            opacity,
            phase,
            hovered,
            old,
        })
    }

    /// The handle of a card on `shared`, holding no other card.
    fn of(shared: Rc<Shared>) -> Preview {
        Preview {
            shared,
            first_visible: Cell::new(None),
            gone: RefCell::new(None),
        }
    }

    pub(crate) fn take_unseen(&self) -> Option<Sender<()>> {
        self.first_visible.take()
    }

    pub(crate) fn when_visible(&self, shown: Sender<()>) {
        self.first_visible.set(Some(shown));
        // With animations off, take_place can finish painting on an
        // already visible host. A fresh window still has a stale frame.
        if let Ok(inner) = self.shared.inner.try_borrow()
            && !needs_frame(&inner)
        {
            self.acknowledge_frame(&inner, None);
        }
    }

    fn acknowledge_frame(&self, inner: &Inner, end: Option<&FrameEnd>) {
        confirm_visible(
            &self.first_visible,
            self.shared.done.get() || self.shared.hwnd.get().is_none(),
            inner.placed.alpha,
            !inner.stale && !inner.broken && inner.replacing.is_none(),
            end,
        );
    }

    /// Whether the card plays its leave: clicked, or lent to a capture's overlay.
    fn leaving(&self) -> bool {
        self.shared.done.get()
            && self.shared.hwnd.get().is_some()
            && self
                .shared
                .inner
                .try_borrow()
                .is_ok_and(|i| matches!(i.phase, Phase::Leaving { .. }))
    }

    /// What stays of `card` when it ends now with no newer card in its place: the card
    /// itself while it plays its leave, else the card it took the place of while that one
    /// does; `None` when neither does. The rest goes at once. The owner keeps what stays,
    /// with its frames, until [`Preview::is_open`] is false.
    pub(crate) fn rest(card: Option<Preview>) -> Option<Preview> {
        let card = card?;
        if card.leaving() {
            return Some(card);
        }
        let gone = *card.gone.take()?;
        gone.is_open().then_some(gone)
    }

    /// Whether the window is still there, or that of the card it took the place of, still
    /// leaving.
    pub fn is_open(&self) -> bool {
        self.shared.hwnd.get().is_some() || self.gone_open()
    }

    /// Whether the card this one took the place of is still leaving.
    fn gone_open(&self) -> bool {
        self.gone
            .try_borrow()
            .is_ok_and(|g| g.as_ref().is_some_and(|g| g.is_open()))
    }

    /// A capture's overlay is about to show over the card, whose frozen picture leaves it
    /// out: the window is lent to the overlay window of its monitor among `owners` (each
    /// with its monitor's bounds; [`Host::lend`]) to stay above it, and the card ends as a
    /// click on its close button does: `Dismissed` at once, then its own leave with the
    /// pointer going through it ([`clicked`]), so nothing brings it back should the capture
    /// be cancelled. A card leaving already (clicked, or the one it took the place of) is
    /// lent and goes on leaving. Nothing when it has ended.
    pub(crate) fn cover(&self, owners: &[(isize, Rect)]) {
        if let Ok(gone) = self.gone.try_borrow()
            && let Some(g) = gone.as_ref()
        {
            g.cover(owners);
        }
        if self.shared.hwnd.get().is_none() {
            return;
        }
        if let Ok(inner) = self.shared.inner.try_borrow()
            && let (Some(host), Some(owner)) = (
                inner.host.as_ref(),
                transient::owner_for(owners, inner.origin),
            )
        {
            host.lend(owner);
        }
        clicked(&self.shared, PreviewAction::Dismissed);
    }

    /// While the card moves, waits for its picture or has something to repaint, the handle
    /// to wait on for its next frame (the frame clock's, asked for its next tick; empty
    /// without one, then wait a short while); `None` when it is still. Wait on it with the
    /// message queue, then call [`Preview::on_frame`].
    pub fn frame_waits(&self) -> Option<transient::FrameWaits> {
        self.frame_due().then(transient::request_frame)
    }

    /// Whether this card, or the one it took the place of, needs a frame.
    fn frame_due(&self) -> bool {
        // Reported but still attached: a clicked card's leave.
        let own = self.shared.hwnd.get().is_some()
            && self.shared.inner.try_borrow().is_ok_and(|inner| {
                needs_frame(&inner)
                    || self.shared.stay_timer.fallback.get().is_some()
                    || self.shared.tip_timer.fallback.get().is_some()
            });
        own || self
            .gone
            .try_borrow()
            .is_ok_and(|g| g.as_ref().is_some_and(|g| g.frame_due()))
    }

    /// Makes the next frame when `signalled` is the frame clock's handle from
    /// [`Preview::frame_waits`], or `None` (the wait timed out): moves and fades the window,
    /// and repaints it if something changed. `renderer`, the one that showed the card,
    /// makes the picture once it has arrived. Returns true only if painting failed.
    pub fn on_frame(&self, signalled: Option<HANDLE>, renderer: Option<&Renderer>) -> bool {
        if let Ok(mut gone) = self.gone.try_borrow_mut()
            && let Some(g) = gone.as_ref()
        {
            g.on_frame(signalled, renderer);
            if !g.is_open() {
                *gone = None;
            }
        }
        let Some(hwnd) = self.shared.hwnd.get() else {
            return false;
        };
        if !transient::is_frame(signalled) {
            return false;
        }
        // Keep the normal delay and the usual cancellation paths even
        // if Windows could not install a timer. No painting while still.
        for timer in [&self.shared.stay_timer, &self.shared.tip_timer] {
            if let Some(id) = timer.fallback_due(Instant::now)
                && let (_, Some(action)) =
                    handle(&self.shared, hwnd, WM_TIMER, WPARAM(id), LPARAM(0))
            {
                finish(&self.shared, action);
                return false;
            }
        }
        let finished = {
            let Ok(mut inner) = self.shared.inner.try_borrow_mut() else {
                return false;
            };
            if !needs_frame(&inner) {
                return false;
            }
            let end = tick(&mut inner, hwnd, renderer, &self.shared.stay_timer);
            self.acknowledge_frame(&inner, end.as_ref());
            end
        };
        if finished.is_some() {
            finish(&self.shared, PreviewAction::Dismissed);
        }
        finished == Some(FrameEnd::PaintFailed)
    }
}

/// What a newer card at `scale` gets of `old`: its window ([`Preview::give_up`]; else it goes
/// at once), and the card to keep until its leave ends. One leaving (clicked, or lent to a
/// capture's overlay) keeps its window until then, the new card entering in another; the
/// card it took the place of, leaving still, goes to the new card.
fn hand_over(old: Option<Preview>, scale: u32) -> (Option<Carry>, Option<Box<Preview>>) {
    match old {
        Some(o) if o.leaving() => (None, Some(Box::new(o))),
        Some(o) => {
            let gone = o.gone.take();
            (o.give_up(scale), gone)
        }
        None => (None, None),
    }
}

/// Whether the card needs frames: it moves, its picture is on the way, its content must
/// be painted again, cross-fades or blends.
fn needs_frame(inner: &Inner) -> bool {
    inner.phase.moving()
        || inner.stale
        || inner.coming.is_some()
        || inner.arrived.is_some()
        || inner.picture_since.is_some()
        || inner.replacing.is_some()
        || inner.looks_moving
        || inner.tip.moving
}

/// A new card's own state, for [`Preview::take_place`].
struct Fresh {
    thumb: Option<Image>,
    coming: Option<Receiver<Bitmap>>,
    layout: PreviewLayout,
    note: PreviewNote,
    auto_save: bool,
    dark: bool,
    stay: Duration,
}

/// What a card is about, besides its picture.
struct Card {
    #[cfg(test)]
    hidden: bool,
    note: PreviewNote,
    auto_save: bool,
    /// The window's name, for Narrator.
    name: PCWSTR,
}

/// Where a card's picture comes from.
#[derive(Clone)]
enum Picture {
    /// A capture, cut and scaled.
    Capture(crate::notify::Picture),
    /// A recording's thumbnail: a PNG file, read, decoded, cut and scaled.
    Png(PathBuf),
    /// None: a message's card.
    None,
}

impl Picture {
    /// The picture for a room of `room` ([`cover`]); empty when there is none.
    fn make(&self, room: Size) -> Bitmap {
        let empty = || Bitmap::new(Size { w: 0, h: 0 });
        match self {
            Picture::Capture(crate::notify::Picture::Whole(src)) => cover(src, room),
            Picture::Capture(crate::notify::Picture::Decode(src)) => {
                src.run().map_or_else(empty, |b| cover(&b, room))
            }
            Picture::Png(path) => match std::fs::read(path) {
                Ok(bytes) => {
                    snip_output::encode::decode_png(&bytes).map_or_else(empty, |b| cover(&b, room))
                }
                Err(e) => {
                    warn!("preview: cannot read the recording's thumbnail: {e}");
                    empty()
                }
            },
            Picture::None => empty(),
        }
    }
}

struct CardPictureJob {
    picture: Picture,
    room: Size,
    tx: mpsc::SyncSender<Bitmap>,
}

/// Persistent lazy worker thread for corner-card thumbnail generation, avoiding a per-card
/// OS thread spawn while keeping zero threads alive until a preview card is shown.
fn card_picture_worker() -> Option<&'static Sender<CardPictureJob>> {
    static WORKER: OnceLock<Option<Sender<CardPictureJob>>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<CardPictureJob>();
            let spawned = std::thread::Builder::new()
                .name("snip-card-picture".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let _ = job.tx.send(job.picture.make(job.room));
                    }
                });
            match spawned {
                Ok(_) => Some(tx),
                Err(_) => None,
            }
        })
        .as_ref()
}

/// Starts making `picture` for `room` on a persistent worker thread; it comes on the
/// returned channel (made here if no thread can start).
fn picture_later(picture: Picture, room: Size) -> Receiver<Bitmap> {
    let (tx, rx) = mpsc::sync_channel(1);
    if let Some(worker) = card_picture_worker()
        && worker
            .send(CardPictureJob {
                picture: picture.clone(),
                room,
                tx: tx.clone(),
            })
            .is_ok()
    {
        return rx;
    }
    let _ = tx.send(picture.make(room));
    rx
}

/// The image of the card's picture `small`; `None` when it is empty.
fn image_of(renderer: &Renderer, small: &Bitmap) -> Result<Option<Image>, WinError> {
    if small.size.w > 0 && small.size.h > 0 {
        renderer.image(small).map(Some)
    } else {
        Ok(None)
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.shared.done.set(true);
        detach(&self.shared);
    }
}

/// Ends the card's use of its window: the window hides and goes back to its slot (or is
/// destroyed, when painting failed), and no message reaches this card any more. The caller
/// holds a reference to `shared` of its own, so taking back the window's one leaves it alive.
fn detach(shared: &Shared) {
    if let Some((host, broken)) = release(shared) {
        host.put_back(&shared.slot, broken);
    }
}

/// Ends the card's use of its window without hiding it: no message reaches this card any
/// more, and the window (with whether it is broken) is handed back, for its slot or for a
/// newer card ([`Preview::give_up`]).
fn release(shared: &Shared) -> Option<(Host, bool)> {
    let hwnd = shared.hwnd.take()?;
    shared.share.take();
    shared.stay_timer.cancel(hwnd);
    shared.tip_timer.cancel(hwnd);
    let taken = shared.inner.try_borrow_mut().ok().and_then(|mut inner| {
        if std::mem::take(&mut inner.through) {
            transient::set_click_through(hwnd, false);
        }
        inner.host.take().map(|h| (h, inner.broken))
    });
    // SAFETY: our window, on this thread. The pointer, if set, came from `Rc::into_raw` in
    // `Preview::show`; clearing it first means it is taken back exactly once.
    unsafe {
        let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
        if !raw.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Rc::from_raw(raw));
        }
    }
    taken
}

/// Maximum consecutive compositor frames to defer painting while waiting for a waitable
/// swap-chain signal before painting anyway so a hidden/occluded surface never stalls.
const MAX_FRAME_DEFERS: u8 = 2;

/// Decides whether a stale card frame should paint on this tick, capping defers at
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

/// Paints the card and shows it. A failure marks the window broken, so it is not kept.
fn paint(inner: &mut Inner) -> Result<(), WinError> {
    inner.stale = false;
    inner.deferred = 0;
    let painted = paint_card(inner);
    if painted.is_err() {
        inner.broken = true;
    }
    painted
}

fn paint_card(inner: &mut Inner) -> Result<(), WinError> {
    let Inner {
        host,
        thumb,
        layout,
        note,
        auto_save,
        dark,
        accent,
        surface,
        hover,
        pressed,
        looks,
        replacing,
        picture_since,
        animate,
        tip,
        ..
    } = inner;
    let Some(target) = host.as_mut().and_then(Host::target_mut) else {
        return Ok(());
    };
    let now = Instant::now();
    let blends = looks.blends_at(now, *animate);
    let view = PreviewView {
        layout,
        note,
        auto_save: *auto_save,
        thumb: thumb.as_ref(),
        dark: *dark,
        accent: *accent,
        surface: *surface,
        hover: *hover,
        pressed: *pressed,
        blends: &blends,
    };
    let mut p = target.begin()?;
    p.use_preview_layers();
    // Clear: Windows' material shows through wherever the card paints nothing.
    p.clear([0, 0, 0, 0]);
    match replacing {
        Some(r) => {
            let from = PreviewView {
                layout: &r.layout,
                note: &r.note,
                auto_save: r.auto_save,
                thumb: r.thumb.as_ref(),
                dark: r.dark,
                accent: r.accent,
                hover: None,
                pressed: None,
                blends: &[],
                ..view
            };
            let t = r.since.map_or(0.0, |s| replace_progress(s, now));
            paint_preview_replacing(&mut p, &from, r.dy, &view, t);
        }
        None => match picture_since {
            Some(s) => paint_preview_picture_in(&mut p, &view, replace_progress(*s, now)),
            None => paint_preview(&mut p, &view),
        },
    }
    let scale = layout.scale_percent;
    if let Some((t, a)) = tip.motion.ghost(now) {
        paint_tooltip(&mut p, &t, *dark, scale, a.opacity);
    }
    if let Some(t) = &tip.shown {
        let opacity = tip.motion.live(now).map_or(1.0, |a| a.opacity);
        paint_tooltip(&mut p, t, *dark, scale, opacity);
    }
    p.finish()?;
    target.present()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = transient::frame_message(hwnd, msg) {
        return r;
    }
    // SAFETY: our window, on its own thread.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Shared;
    if raw.is_null() {
        // SAFETY: the default handling, with the message's own arguments.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    if msg == WM_NCDESTROY {
        // SAFETY: as above; the last message to this window, after which no message
        // reads the pointer.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        // SAFETY: `raw` came from `Rc::into_raw` in `Preview::show`; this takes back the
        // window's reference exactly once.
        let shared = unsafe { Rc::from_raw(raw) };
        shared.hwnd.set(None);
        drop(shared);
        // SAFETY: as above.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: the window's reference keeps `raw` alive until WM_NCDESTROY; one more
    // reference keeps it alive through this call even if the window is destroyed in it.
    let shared = unsafe {
        Rc::increment_strong_count(raw);
        Rc::from_raw(raw)
    };
    if sharing::handle(&shared, hwnd, msg, wp, lp) {
        return LRESULT(0);
    }
    let (result, finished) = handle(&shared, hwnd, msg, wp, lp);
    match finished {
        Some(action) if msg == WM_LBUTTONUP => clicked(&shared, action),
        Some(action) => finish(&shared, action),
        None => {}
    }
    match result {
        Some(r) => r,
        // SAFETY: the default handling, with the message's own arguments.
        None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Only an explicit action can dismiss a failed save. A stationary card needs no frames.
fn start_stay(inner: &Inner, hwnd: HWND, timer: &CardTimer) {
    if inner.hovered || matches!(inner.note, PreviewNote::SaveFailed { .. }) {
        return;
    }
    let ms = u32::try_from(inner.stay.as_millis()).unwrap_or(u32::MAX);
    timer.start(hwnd, ms);
}

/// Only pause the stay if Windows will tell us when to resume it.
/// A later move retries a failed tracking request.
fn begin_hover(hovered: &mut bool, track: impl FnOnce() -> bool) -> bool {
    if *hovered || !track() {
        return false;
    }
    *hovered = true;
    true
}

/// Handles `msg`. Returns the result (`None` for the default handling) and the action
/// that ends the card, if any. Never ends the card itself, so no borrow of the state is
/// held while the window is destroyed or `on_action` runs.
fn handle(
    shared: &Shared,
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> (Option<LRESULT>, Option<PreviewAction>) {
    let Ok(mut inner) = shared.inner.try_borrow_mut() else {
        return (None, None);
    };
    if msg == WM_DESTROY {
        // Destroyed while still in use (not the usual way, which hides it first): release
        // the swap chain while the window still exists; the window is not kept.
        inner.broken = true;
        if let Some(host) = inner.host.as_mut() {
            host.release_target();
        }
        return (Some(LRESULT(0)), None);
    }
    if shared.done.get() {
        return (None, None);
    }
    let handled = Some(LRESULT(0));
    match msg {
        WM_SETTINGCHANGE => {
            set_motion(&mut inner, animations_enabled());
            (None, None)
        }
        WM_TIMER if shared.stay_timer.matches(wp.0) => {
            shared.stay_timer.cancel(hwnd);
            if inner.hovered || inner.phase != Phase::Shown {
                return (handled, None);
            }
            if !inner.animate {
                return (handled, Some(PreviewAction::Dismissed));
            }
            // The owner's loop sees the motion and asks for frames.
            inner.phase = Phase::Leaving {
                start: Instant::now(),
                from_opacity: inner.opacity,
                from_offset: inner.offset,
            };
            (handled, None)
        }
        WM_MOUSEMOVE => {
            if begin_hover(&mut inner.hovered, || {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `track` is a live, complete TRACKMOUSEEVENT for our window.
                unsafe { TrackMouseEvent(&mut track) }.is_ok()
            }) {
                // Stay while the pointer is over the card; come back if it was going.
                shared.stay_timer.cancel(hwnd);
                if let Phase::Leaving { .. } = inner.phase {
                    inner.phase = Phase::Entering {
                        start: Instant::now(),
                        from_opacity: inner.opacity,
                        from_offset: inner.offset,
                    };
                }
            }
            let p = client_point(lp);
            let name = inner.layout.name_at(p);
            speak_hover(&mut inner, hwnd, name);
            let resting = inner.layout.tip_at(p).map(|b| b.action);
            if resting != inner.tip.on {
                hide_tip(&mut inner, hwnd, &shared.tip_timer);
                if resting.is_some() {
                    inner.tip.on = resting;
                    let ms = snip_win::mouse_hover_time().as_millis();
                    shared
                        .tip_timer
                        .start(hwnd, u32::try_from(ms).unwrap_or(400));
                }
            }
            let hover = inner.layout.hit(p);
            if hover != inner.hover {
                inner.hover = hover;
                inner.stale = true;
                sync_looks(&mut inner);
            }
            (handled, None)
        }
        WM_TIMER if shared.tip_timer.matches(wp.0) => {
            shared.tip_timer.cancel(hwnd);
            show_tip(&mut inner);
            (handled, None)
        }
        WM_MOUSELEAVE => {
            inner.hovered = false;
            speak_hover(&mut inner, hwnd, None);
            hide_tip(&mut inner, hwnd, &shared.tip_timer);
            let had_hover = inner.hover.take().is_some();
            let had_press = inner.pressed.take().is_some();
            if had_hover || had_press {
                inner.stale = true;
                sync_looks(&mut inner);
            }
            if inner.phase == Phase::Shown {
                // The full stay again from when the pointer leaves.
                start_stay(&inner, hwnd, &shared.stay_timer);
            }
            (handled, None)
        }
        WM_LBUTTONDOWN => {
            hide_tip(&mut inner, hwnd, &shared.tip_timer);
            inner.pressed = inner
                .layout
                .hit(client_point(lp))
                .filter(|action| *action != PreviewAction::Share || inner.replacing.is_none());
            inner.stale = true;
            sync_looks(&mut inner);
            (handled, None)
        }
        WM_LBUTTONUP => {
            let action = inner.layout.hit(client_point(lp));
            let pressed = inner.pressed.take();
            if action != pressed {
                inner.stale = true;
            }
            sync_looks(&mut inner);
            (handled, action.filter(|_| action == pressed))
        }
        WM_PAINT => {
            // Repainted at the next frame; the default handling validates the window.
            inner.stale = true;
            (None, None)
        }
        _ => (None, None),
    }
}

/// The card itself for Narrator: named by its lines (`text`).
fn card_description(text: &str) -> Description<'_> {
    Description {
        name: text,
        role: ROLE_SYSTEM_CLIENT,
        state: 0,
    }
}

/// The card shows: Narrator says its lines ([`preview_announcement`]) once, after what it is
/// saying, and they stay the card's name. Nothing while no client listens.
fn speak_appearance(inner: &mut Inner, hwnd: HWND) {
    if !inner.voice.appear() || !announce::clients_listening() {
        return;
    }
    let text = preview_announcement(&inner.note, inner.auto_save);
    announce::describe(hwnd, &card_description(&text), None);
    announce::announce(hwnd, &text, Urgency::Polite);
}

/// The pointer moved onto the button named `name` (`None`: the card itself, or off it):
/// the card's client object stands for that button for Narrator, a name change telling
/// so, as the toolbar's stands for its focused button. Nothing while no client listens.
fn speak_hover(inner: &mut Inner, hwnd: HWND, name: Option<&'static str>) {
    if !inner.voice.hover(name) || !announce::clients_listening() {
        return;
    }
    let event = Some(EVENT_OBJECT_NAMECHANGE);
    match name {
        Some(name) => announce::describe(
            hwnd,
            &Description {
                name,
                role: ROLE_SYSTEM_PUSHBUTTON,
                state: 0,
            },
            event,
        ),
        None => {
            let text = preview_announcement(&inner.note, inner.auto_save);
            announce::describe(hwnd, &card_description(&text), event);
        }
    }
}

/// The tooltip of the icon button the pointer rests on ([`CardTip::on`]) shows, centred
/// above it and kept on the card.
fn show_tip(inner: &mut Inner) {
    let Some(b) = inner
        .tip
        .on
        .and_then(|on| inner.layout.buttons.iter().find(|b| b.action == on))
    else {
        return;
    };
    let r = b.rect;
    let tooltip = tooltip_above(
        b.label,
        (r.left + r.right) / 2,
        (r.top, r.bottom),
        inner.layout.scale_percent,
        inner.layout.card,
    );
    let tip = &mut inner.tip;
    tip.shown = Some(tooltip);
    tip.motion.update(tip.shown.as_ref(), Instant::now());
    tip.moving = inner.animate;
    inner.stale = true;
}

/// The tooltip goes (fading out), and so does its wait for the hover time.
fn hide_tip(inner: &mut Inner, hwnd: HWND, timer: &CardTimer) {
    inner.tip.on = None;
    timer.cancel(hwnd);
    if inner.tip.shown.take().is_some() {
        inner.tip.motion.update(None, Instant::now());
        inner.tip.moving = inner.animate;
        inner.stale = true;
    }
}

fn set_motion(inner: &mut Inner, on: bool) {
    if inner.animate == on {
        return;
    }
    inner.animate = on;
    inner.tip.motion.set_enabled(on);
    if !on {
        inner.picture_since = None;
        inner.tip.moving = false;
        inner.looks = PreviewLooks::default();
        inner.looks_moving = false;
        sync_looks(inner);
        inner.stale = true;
    }
}

/// The buttons' looks follow the pointer's hover and press: a change starts their blend.
fn sync_looks(inner: &mut Inner) {
    let now = Instant::now();
    if inner.looks.set(
        &inner.layout,
        inner.hover,
        inner.pressed,
        now,
        inner.animate,
    ) {
        inner.looks_moving = inner.animate;
    }
}

/// Takes the picture from the worker thread once it is there, and makes its image with
/// `renderer` (kept until one is given).
fn take_picture(inner: &mut Inner, renderer: Option<&Renderer>) {
    if let Some(coming) = &inner.coming {
        match coming.try_recv() {
            Ok(b) => {
                inner.coming = None;
                inner.arrived = Some(b);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => inner.coming = None,
        }
    }
    if let Some(r) = renderer
        && let Some(b) = inner.arrived.take()
    {
        match image_of(r, &b) {
            Ok(image) => {
                // A newer card's cross-fade brings its picture in already.
                if inner.animate && inner.replacing.is_none() && image.is_some() {
                    inner.picture_since = Some(Instant::now());
                }
                inner.thumb = image;
                inner.stale = true;
            }
            Err(e) => warn!("preview: no picture: {e}"),
        }
    }
}

#[derive(PartialEq, Debug)]
enum FrameEnd {
    Left,
    PaintFailed,
}

// A hidden first present, a deferred repaint and a leave after cover()
// all have a window, but none proves that the new card was visible.
fn confirm_visible(
    pending: &Cell<Option<Sender<()>>>,
    dismissed: bool,
    alpha: u8,
    painted: bool,
    end: Option<&FrameEnd>,
) {
    if !dismissed
        && alpha > 0
        && painted
        && end.is_none()
        && let Some(shown) = pending.take()
    {
        let _ = shown.send(());
    }
}

fn advance_blend(inner: &mut Inner, now: Instant) {
    // The old card's content cross-fades out once the new picture is made, so it does not
    // arrive after the fade; repainted at each frame and once at the end.
    let picture_ready = inner.coming.is_none() && inner.arrived.is_none();
    if let Some(r) = inner.replacing.as_mut() {
        if picture_ready && !inner.animate {
            // Keep the old card until the first successful paint of its replacement.
            r.since = Some(now.checked_sub(PREVIEW_BLEND).unwrap_or(now));
        } else if picture_ready && r.since.is_none() {
            r.since = Some(now);
        }
        inner.stale |= r.since.is_some();
    }
}

/// One frame. Losing the renderer must not count as dismissing a failed save.
fn tick(
    inner: &mut Inner,
    hwnd: HWND,
    renderer: Option<&Renderer>,
    timer: &CardTimer,
) -> Option<FrameEnd> {
    let now = Instant::now();
    take_picture(inner, renderer);
    advance_blend(inner, now);
    // The picture fades in: painted at each frame, and once more at its end.
    if let Some(since) = inner.picture_since {
        inner.stale = true;
        if now.saturating_duration_since(since) >= PREVIEW_BLEND {
            inner.picture_since = None;
        }
    }
    if inner.looks_moving {
        inner.stale = true;
        inner.looks_moving = inner.looks.running(now, inner.animate);
    }
    if inner.tip.moving {
        inner.stale = true;
        inner.tip.moving = inner.tip.motion.running(now);
    }
    let mut ended = None;
    let mut entered = false;
    if inner.phase.moving() {
        let f = transient::frame(&CARD_MOTION, inner.phase, now, inner.animate);
        inner.opacity = f.opacity;
        inner.offset = f.offset;
        let placed = Placement::of(&f, inner.origin.y, inner.scale);
        transient::apply_placement(hwnd, inner.origin.x, inner.placed, placed);
        inner.placed = placed;
        if let (Phase::Entering { .. }, Some(p)) = (inner.phase, &mut inner.pacing) {
            p.record(now);
            if f.done {
                log_entrance("card", p);
                inner.pacing = None;
            }
        }
        if f.done {
            match inner.phase {
                Phase::Entering { .. } => entered = true,
                Phase::Leaving { .. } => ended = Some(FrameEnd::Left),
                Phase::Shown => {}
            }
        }
    }
    if ended.is_none() && inner.stale {
        let ready = inner
            .host
            .as_mut()
            .and_then(Host::target_mut)
            .is_none_or(|t| t.frame_waitable().is_none() || t.frame_ready());
        if should_paint_frame(ready, &mut inner.deferred) {
            if paint(inner).is_err() {
                return Some(FrameEnd::PaintFailed);
            }
            // A paced target can defer the last frame past the blend duration.
            if inner
                .replacing
                .as_ref()
                .and_then(|r| r.since)
                .is_some_and(|since| now.saturating_duration_since(since) >= PREVIEW_BLEND)
            {
                inner.replacing = None;
            }
        }
    }
    // With effects off, the entrance still needs its first visible present.
    if entered && !inner.stale {
        inner.phase = Phase::Shown;
        start_stay(inner, hwnd, timer);
    }
    ended
}

/// Ends the card: hides the window (see [`detach`]), then reports `action` unless an
/// action was reported already (a clicked card's leave has ended). No borrow of the state
/// may be held.
fn finish(shared: &Shared, action: PreviewAction) {
    let reported = shared.done.replace(true);
    detach(shared);
    if !reported {
        (shared.on_action)(action);
    }
}

/// Except for Share, a click ends the card at once (the editor must not wait for the
/// card), while the card plays its own leave ([`leave_now`]) and then lets its window go
/// with nothing more reported ([`finish`]). At once without a leave. No borrow of the state
/// may be held.
fn clicked(shared: &Shared, action: PreviewAction) {
    if action == PreviewAction::Share {
        sharing::request(shared);
        return;
    }
    shared.share.take();
    if shared.done.replace(true) {
        return;
    }
    if !leave_now(shared) {
        detach(shared);
    }
    (shared.on_action)(action);
}

/// Starts the card's leave ([`CARD_MOTION`]) from where it is now, the pointer going through
/// it from now on, so no hover brings it back; its stay and tooltip end. False, starting
/// nothing, when it should go at once instead: Windows' "Animation effects" are off, or it
/// has no window.
fn leave_now(shared: &Shared) -> bool {
    let Some(hwnd) = shared.hwnd.get() else {
        return false;
    };
    let Ok(mut inner) = shared.inner.try_borrow_mut() else {
        return false;
    };
    if !inner.animate {
        return false;
    }
    shared.stay_timer.cancel(hwnd);
    hide_tip(&mut inner, hwnd, &shared.tip_timer);
    transient::click_through(hwnd);
    inner.through = true;
    if !matches!(inner.phase, Phase::Leaving { .. }) {
        inner.phase = Phase::Leaving {
            start: Instant::now(),
            from_opacity: inner.opacity,
            from_offset: inner.offset,
        };
    }
    true
}

#[cfg(test)]
impl Preview {
    pub(crate) fn paint_for_tests(
        renderer: &Renderer,
        picture: crate::notify::Picture,
        note: PreviewNote,
        action: Box<dyn Fn(PreviewAction)>,
    ) -> Preview {
        let p = Self::show_card(
            renderer,
            &HostSlot::default(),
            Picture::Capture(picture),
            Card {
                hidden: true,
                note,
                auto_save: true,
                name: NAME,
            },
            4,
            action,
            None,
        )
        .unwrap();
        let hwnd = p.shared.hwnd.get().unwrap();
        let timer = &p.shared.stay_timer;
        {
            let mut inner = p.shared.inner.borrow_mut();
            assert!(inner.stale);
            // A compressed picture still needs frames until the decoder replies.
            if let Some(coming) = inner.coming.take() {
                inner.arrived = Some(coming.recv_timeout(Duration::from_secs(5)).unwrap());
            }
            for _ in 0..=MAX_FRAME_DEFERS {
                assert_eq!(tick(&mut inner, hwnd, Some(renderer), timer), None);
                if !inner.stale {
                    break;
                }
            }
            assert!(!inner.stale && !inner.broken);
        }
        assert_eq!(timer.id.get(), 0);
        assert!(timer.fallback.get().is_none() && !p.frame_due());
        // A timer already in the queue from the previous card cannot end this one.
        assert!(
            handle(&p.shared, hwnd, WM_TIMER, WPARAM(2), LPARAM(0))
                .1
                .is_none()
        );
        p
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use snip_render::Backend;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };

    /// Narrator hears a card's lines once, when it appears: not again for its picture, a
    /// repaint or the pointer; a newer card is a new voice and says its own. The pointer's
    /// button is news only when it changes.
    #[test]
    fn a_card_is_announced_once_and_each_button_when_reached() {
        let mut voice = CardVoice::default();
        assert!(voice.appear());
        assert!(!voice.appear());
        assert!(!voice.appear());
        assert!(CardVoice::default().appear());

        assert!(!voice.hover(None));
        assert!(voice.hover(Some("Close")));
        assert!(!voice.hover(Some("Close")));
        assert!(voice.hover(Some("Mark up")));
        assert!(voice.hover(None));
        assert!(!voice.hover(None));
        assert!(!voice.appear());
    }

    #[test]
    fn card_timeout_waits_for_the_first_post_show_paint() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let card = Card {
            hidden: true,
            note: PreviewNote::None,
            auto_save: true,
            name: NAME,
        };
        let p = Preview::show_card(
            &renderer,
            &HostSlot::default(),
            Picture::None,
            card,
            4,
            Box::new(|_| {}),
            None,
        )
        .unwrap();
        let timer = &p.shared.stay_timer;
        let hwnd = p.shared.hwnd.get().unwrap();
        let mut inner = p.shared.inner.borrow_mut();
        assert!(inner.stale && !inner.animate);
        assert_eq!(timer.id.get(), 0);
        for _ in 0..=MAX_FRAME_DEFERS {
            assert_eq!(tick(&mut inner, hwnd, Some(&renderer), timer), None);
            if !inner.stale {
                break;
            }
            assert_eq!(timer.id.get(), 0);
        }
        assert!(!inner.stale && timer.id.get() != 0);
    }

    /// Shows a card of a grey picture for 1 second and pumps messages and frames until it
    /// reports. Keep the pointer away from the bottom right corner, or it stays.
    #[test]
    #[ignore = "desktop: shows a window; run with --ignored when the user is away"]
    fn times_out_with_exactly_one_dismissed() {
        snip_win::set_dpi_awareness().unwrap();
        let renderer = Renderer::new(Backend::Software).unwrap();
        let mut thumb = Bitmap::new(Size { w: 640, h: 360 });
        thumb.bgra.fill(0x80);
        let thumb = std::sync::Arc::new(thumb);
        let got = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&got);
        let slot = HostSlot::default();
        let preview = Preview::show(
            &renderer,
            &slot,
            crate::notify::Picture::Whole(thumb),
            PreviewNote::None,
            true,
            1,
            move |a| {
                sink.borrow_mut().push(a);
            },
            None,
        )
        .unwrap();
        assert!(preview.is_open());
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut msg = MSG::default();
        while Instant::now() < deadline {
            // SAFETY: `msg` is a live local; this thread's own messages.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if preview.frame_waits().is_some() {
                preview.on_frame(None, Some(&renderer));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*got.borrow(), vec![PreviewAction::Dismissed]);
        assert!(!preview.is_open());
        // The window waits, hidden, for the next card.
        assert!(slot.borrow().is_some());
    }

    /// A newer card takes the old one's window where it is, at its
    /// opacity, and reports nothing for the old one; dropping it, as a capture does, hides
    /// it at once.
    #[test]
    #[ignore = "desktop: shows a window; run with --ignored when the user is away"]
    fn a_newer_card_takes_the_window_where_it_is_and_a_capture_clears_it_at_once() {
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        snip_win::set_dpi_awareness().unwrap();
        let renderer = Renderer::new(Backend::Software).unwrap();
        let slot = HostSlot::default();
        let got = Rc::new(RefCell::new(Vec::new()));
        let message = |title: &'static str| {
            PreviewNote::ClipMessage(snip_render::ClipWarning::new(title, "A line."))
        };
        let sink = Rc::clone(&got);
        let first = Preview::show_clip(
            &renderer,
            &slot,
            message("First"),
            None,
            true,
            5,
            move |a| sink.borrow_mut().push(a),
            None,
        )
        .unwrap();
        let hwnd = first.shared.hwnd.get().unwrap();
        let until = Instant::now() + Duration::from_millis(100);
        while Instant::now() < until {
            if first.frame_waits().is_some() {
                first.on_frame(None, Some(&renderer));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let before = first.shared.inner.borrow().placed;
        let second = Preview::show_clip(
            &renderer,
            &slot,
            message("Second"),
            None,
            true,
            5,
            |_| {},
            Some(first),
        )
        .unwrap();
        assert_eq!(second.shared.hwnd.get(), Some(hwnd));
        assert_eq!(second.shared.inner.borrow().placed, before);
        assert!(second.shared.inner.borrow().replacing.is_some());
        drop(second);
        // SAFETY: plain query of our own window.
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        assert!(got.borrow().is_empty(), "the old card reports nothing");
    }

    /// A card on a hidden window of its class, never shown, its actions collected; at rest,
    /// or with `animate` false as with Windows' "Animation effects" off. With `renderer` the
    /// window is a host's (made by it, going back to the card's slot when it ends); without,
    /// it has no swap chain (it paints nothing): destroy the window after.
    fn hidden_card(
        animate: bool,
        renderer: Option<&Renderer>,
    ) -> (Rc<Shared>, Rc<RefCell<Vec<PreviewAction>>>) {
        let rect = Rect {
            left: 0,
            top: 0,
            right: 360,
            bottom: 300,
        };
        let host = renderer.map(|r| Host::new(r, CLASS, NAME, Some(wndproc), rect, false).unwrap());
        let hwnd = match &host {
            Some(h) => h.hwnd(),
            None => transient::create_window(CLASS, NAME, Some(wndproc), rect, 0.0).unwrap(),
        };
        card_state(animate, rect, hwnd, host)
    }

    fn card_state(
        animate: bool,
        rect: Rect,
        hwnd: HWND,
        host: Option<Host>,
    ) -> (Rc<Shared>, Rc<RefCell<Vec<PreviewAction>>>) {
        let note = PreviewNote::None;
        let got = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&got);
        let shared = Rc::new(Shared {
            share: RefCell::default(),
            stay_timer: CardTimer::default(),
            tip_timer: CardTimer::default(),
            inner: RefCell::new(Inner {
                host,
                broken: false,
                thumb: None,
                coming: None,
                arrived: None,
                picture_since: None,
                stale: false,
                deferred: 0,
                layout: preview_layout(rect, 100, &note),
                note,
                auto_save: false,
                dark: false,
                accent: [0; 4],
                surface: snip_render::Surface::Solid,
                origin: Point { x: 0, y: 0 },
                scale: 100,
                offset: 0.0,
                opacity: 1.0,
                placed: Placement { alpha: 255, y: 0 },
                phase: Phase::Shown,
                animate,
                stay: Duration::from_secs(4),
                hovered: true,
                hover: None,
                pressed: None,
                looks: PreviewLooks::default(),
                looks_moving: false,
                replacing: None,
                pacing: None,
                voice: CardVoice::default(),
                tip: CardTip::new(animate),
                through: false,
            }),
            on_action: Box::new(move |a| sink.borrow_mut().push(a)),
            slot: HostSlot::default(),
            hwnd: Cell::new(Some(hwnd)),
            done: Cell::new(false),
        });
        (shared, got)
    }

    #[test]
    fn motion_pass_card_settles_without_replaying_the_picture_or_hover() {
        let (shared, _) = card_state(true, SHARE_RECT, HWND::default(), None);
        let mut inner = shared.inner.borrow_mut();
        inner.looks_moving = true;
        inner.tip.moving = true;
        inner.picture_since = Some(Instant::now());
        set_motion(&mut inner, false);
        assert!(inner.stale && !inner.animate);
        assert!(!inner.looks_moving && !inner.tip.moving && inner.picture_since.is_none());
        inner.stale = false;
        set_motion(&mut inner, true);
        assert!(inner.animate && !inner.stale);
    }

    #[test]
    fn a_quit_card_interrupted_while_away_only_counts_a_frame_after_return() {
        let rect = Rect {
            left: 0,
            top: 0,
            right: 360,
            bottom: 340,
        };
        let (shared, _) = card_state(false, rect, HWND::default(), None);
        shared.inner.borrow_mut().stale = true;
        let card = Preview::of(Rc::clone(&shared));
        let (tx, rx) = mpsc::channel();
        card.when_visible(tx);
        let retry = card.take_unseen().unwrap();
        confirm_visible(&card.first_visible, false, 35, true, None);
        assert!(rx.try_recv().is_err());
        card.when_visible(retry);
        confirm_visible(&card.first_visible, false, 35, true, None);
        shared.hwnd.take();
        rx.try_recv().unwrap();
        assert!(card.take_unseen().is_none());
    }

    #[test]
    fn a_quit_card_already_painted_without_effects_needs_no_next_frame() {
        let rect = Rect {
            left: 0,
            top: 0,
            right: 360,
            bottom: 340,
        };
        for stale in [true, false] {
            let (shared, _) = card_state(false, rect, HWND::default(), None);
            shared.inner.borrow_mut().stale = stale;
            let card = Preview::of(Rc::clone(&shared));
            let (tx, rx) = mpsc::channel();
            card.when_visible(tx);
            shared.hwnd.take();
            assert_eq!(rx.try_recv().is_ok(), !stale);
        }
    }

    const SHARE_RECT: Rect = Rect {
        left: 0,
        top: 0,
        right: 360,
        bottom: 340,
    };

    #[test]
    fn windows_review_share_waits_for_the_replacement_to_paint() {
        let rect = SHARE_RECT;
        let hwnd = HWND::default();
        let (shared, got) = card_state(true, rect, hwnd, None);
        shared.inner.borrow_mut().hover = Some(PreviewAction::Share);
        for since in [None, Some(Instant::now())] {
            shared.inner.borrow_mut().replacing = Some(Replaced {
                layout: preview_layout(rect, 100, &PreviewNote::None),
                note: PreviewNote::None,
                auto_save: false,
                thumb: None,
                dark: false,
                accent: [0; 4],
                dy: 0.,
                since,
            });
            clicked(&shared, PreviewAction::Share);
            assert!(share_key(&shared));
            assert!(got.borrow().is_empty());
            assert!(!shared.stay_timer.suspended.get());
        }
        let button = sharing::anchor(&shared.inner.borrow().layout).unwrap();
        let point = LPARAM(((button.y - 1) << 16 | (button.x + 1)) as isize);
        handle(&shared, hwnd, WM_LBUTTONDOWN, WPARAM(0), point);
        {
            let mut inner = shared.inner.borrow_mut();
            advance_blend(&mut inner, Instant::now() + PREVIEW_BLEND);
            assert!(!should_paint_frame(false, &mut inner.deferred));
            assert!(inner.replacing.is_some());
            inner.replacing = None;
        }
        assert_eq!(
            handle(&shared, hwnd, WM_LBUTTONUP, WPARAM(0), point).1,
            None
        );
        clicked(&shared, PreviewAction::Share);
        clicked(&shared, PreviewAction::Share);
        assert_eq!(*got.borrow(), [PreviewAction::Share]);
        shared.hwnd.take();
    }

    fn share_key(shared: &Shared) -> bool {
        use windows::Win32::UI::{
            Input::KeyboardAndMouse::VK_SPACE, WindowsAndMessaging::WM_KEYDOWN,
        };
        sharing::handle(
            shared,
            HWND::default(),
            WM_KEYDOWN,
            WPARAM(VK_SPACE.0.into()),
            LPARAM(0),
        )
    }

    fn during_preparation(menu: bool) {
        let (shared, got) = card_state(false, SHARE_RECT, HWND::default(), None);
        clicked(&shared, PreviewAction::Share);
        let card = Preview::of(Rc::clone(&shared));
        let (release, stalled) = mpsc::channel::<()>();
        let job = snip_win::share::Job::start(std::sync::Arc::new(|| {}), move |_| {
            let _ = stalled.recv_timeout(Duration::from_secs(5));
            Err(WinError::new("stall", windows::Win32::Foundation::E_FAIL.0))
        })
        .unwrap();
        card.set_share(Some(job));
        if menu {
            let _ = sharing::pause(&shared);
        } else {
            clicked(&shared, PreviewAction::Share);
        }
        shared.hwnd.take();
        drop(release);
        assert!(shared.share.borrow().is_some());
        assert_eq!(*got.borrow(), [PreviewAction::Share]);
    }

    #[test]
    fn windows_review_menu_keeps_an_unsent_share() {
        during_preparation(true);
    }
    #[test]
    fn windows_review_another_click_keeps_the_same_preparation() {
        during_preparation(false);
    }

    #[test]
    fn share_keeps_the_card_and_resumes_after_failure_without_a_window() {
        for animate in [false, true] {
            let (shared, got) = card_state(animate, SHARE_RECT, HWND::default(), None);
            shared.inner.borrow_mut().hover = Some(PreviewAction::Share);
            clicked(&shared, PreviewAction::Share);
            assert!(shared.stay_timer.suspended.get());
            assert!(!shared.done.get());
            assert_eq!(shared.inner.borrow().phase, Phase::Shown);
            let card = Preview::of(Rc::clone(&shared));
            // Hover suppresses the timer. Neither branch uses a real HWND.
            let failed = || WinError::new("share stand-in", windows::Win32::Foundation::E_FAIL.0);
            let (done, ready) = mpsc::channel();
            let wake = std::sync::Arc::new(move || {
                let _ = done.send(());
            });
            card.set_share(Some(
                snip_win::share::Job::start(wake, move |_| Err(failed())).unwrap(),
            ));
            ready.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(card.poll_share().is_err());
            assert!(shared.share.borrow().is_none());
            assert!(!shared.stay_timer.suspended.get());
            assert!(share_key(&shared));
            assert_eq!(*got.borrow(), [PreviewAction::Share; 2]);
            assert!(!shared.done.get());
            shared.hwnd.take();
        }
    }

    fn replace_hidden(first: Preview, animate: bool, top: i32) -> Preview {
        let carry = first.give_up(100).unwrap();
        let layout = preview_layout(carry.old.layout.card, 100, &PreviewNote::None);
        let card = layout.card.translate(0, top);
        let fresh = Fresh {
            thumb: None,
            coming: None,
            layout,
            note: PreviewNote::None,
            auto_save: false,
            dark: false,
            stay: Duration::from_secs(4),
        };
        Preview::take_place(
            carry,
            fresh,
            card,
            100,
            NAME,
            animate,
            &HostSlot::default(),
            Box::new(|_| {}),
        )
        .unwrap()
    }

    #[test]
    fn a_third_card_keeps_the_picture_still_on_screen() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let (shared, _) = hidden_card(true, Some(&renderer));
        let media = shared.inner.borrow().layout.media;
        let mut picture = Bitmap::new(media.size());
        picture.bgra.fill(255);
        shared.inner.borrow_mut().thumb = Some(renderer.image(&picture).unwrap());
        let second = replace_hidden(Preview::of(shared), true, 12);
        let (_tx, rx) = mpsc::sync_channel(1);
        second.shared.inner.borrow_mut().coming = Some(rx);
        let third = replace_hidden(second, true, 20);
        let inner = third.shared.inner.borrow();
        let old = inner.replacing.as_ref().unwrap();
        let mut target = renderer.offscreen(inner.layout.card.size()).unwrap();
        let mut painter = target.begin().unwrap();
        painter.clear([0, 0, 0, 255]);
        let view = PreviewView {
            layout: &old.layout,
            note: &old.note,
            auto_save: old.auto_save,
            thumb: old.thumb.as_ref(),
            dark: old.dark,
            accent: old.accent,
            surface: Surface::Solid,
            hover: None,
            pressed: None,
            blends: &[],
        };
        paint_preview_replacing(&mut painter, &view, old.dy, &view, 0.0);
        painter.finish().unwrap();
        let painted = target.read_back().unwrap();
        let middle = ((media.top + media.bottom) / 2 - 20) as usize * painted.size.w as usize
            + ((media.left + media.right) / 2) as usize;
        assert_eq!(&painted.bgra[4 * middle..4 * middle + 4], &[255; 4]);
        assert_eq!(old.dy, -20.0);
        assert!(old.since.is_none());
    }

    #[test]
    fn a_replacement_with_effects_off_lands_at_full_opacity() {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let (shared, _) = hidden_card(true, Some(&renderer));
        {
            let mut first = shared.inner.borrow_mut();
            first.phase = Phase::enter(&CARD_MOTION, Instant::now());
            first.opacity = 0.25;
            first.offset = 5.0;
        }
        let next = replace_hidden(Preview::of(shared), false, 40);
        let inner = next.shared.inner.borrow();
        assert_eq!(inner.placed, Placement { alpha: 255, y: 40 });
        assert_eq!(inner.phase, Phase::Shown);
        assert!(!needs_frame(&inner));
    }

    /// Whether the pointer goes through `hwnd`.
    fn goes_through(hwnd: HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, WS_EX_TRANSPARENT};
        // SAFETY: a plain query of our window.
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        style & WS_EX_TRANSPARENT.0 as isize != 0
    }

    /// The card's phase as if it had begun `ago`.
    fn began(shared: &Shared, ago: Duration) {
        let mut inner = shared.inner.borrow_mut();
        let start = Instant::now().checked_sub(ago).unwrap();
        inner.phase = match inner.phase {
            Phase::Entering {
                from_opacity,
                from_offset,
                ..
            } => Phase::Entering {
                start,
                from_opacity,
                from_offset,
            },
            Phase::Leaving {
                from_opacity,
                from_offset,
                ..
            } => Phase::Leaving {
                start,
                from_opacity,
                from_offset,
            },
            Phase::Shown => Phase::Shown,
        };
    }

    /// A click on the card reports its action at once and the card then plays its own
    /// leave, the pointer going through it; the leave's end lets the window go and reports
    /// no second `Dismissed`. Without "Animation effects" it goes at once.
    #[test]
    fn a_click_reports_at_once_then_the_card_plays_its_leave() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let (shared, got) = hidden_card(true, None);
        let hwnd = shared.hwnd.get().unwrap();
        let preview = Preview::of(Rc::clone(&shared));
        clicked(&shared, PreviewAction::Open);
        assert_eq!(*got.borrow(), vec![PreviewAction::Open]);
        assert!(matches!(
            shared.inner.borrow().phase,
            Phase::Leaving { from_opacity, .. } if from_opacity == 1.0
        ));
        assert!(goes_through(hwnd));
        assert!(preview.is_open());
        assert!(preview.frame_waits().is_some(), "its leave needs frames");
        preview.on_frame(None, None);
        assert!(preview.is_open(), "still leaving");
        began(&shared, CARD_MOTION.leave);
        preview.on_frame(None, None);
        assert!(!preview.is_open());
        assert!(
            !goes_through(hwnd),
            "takes the pointer again for the next card"
        );
        assert_eq!(
            *got.borrow(),
            vec![PreviewAction::Open],
            "no second Dismissed"
        );
        drop(preview);
        // SAFETY: our window, on this thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();

        let (shared, got) = hidden_card(false, None);
        let hwnd = shared.hwnd.get().unwrap();
        clicked(&shared, PreviewAction::Dismissed);
        assert_eq!(*got.borrow(), vec![PreviewAction::Dismissed]);
        assert!(shared.hwnd.get().is_none(), "gone at once");
        assert!(!goes_through(hwnd));
        // SAFETY: as above.
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    /// A card still playing its leave (clicked, or lent to a capture's overlay) is not cut off
    /// in one frame: a newer card neither takes its window nor drops it but keeps it, with
    /// its frames, until the leave ends; with no newer card it stays the same way.
    #[test]
    fn a_leaving_card_plays_its_leave_to_the_end() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let (shared, got) = hidden_card(true, None);
        let hwnd = shared.hwnd.get().unwrap();
        clicked(&shared, PreviewAction::Open);
        let leaving = Preview::of(Rc::clone(&shared));
        let (carry, gone) = hand_over(Some(leaving), 100);
        assert!(carry.is_none(), "its window is not taken");
        let gone = gone.expect("kept by the newer card");
        assert_eq!(shared.hwnd.get(), Some(hwnd), "still showing");

        let (newer_shared, _) = hidden_card(true, None);
        let newer_hwnd = newer_shared.hwnd.get().unwrap();
        let newer = Preview::of(Rc::clone(&newer_shared));
        *newer.gone.borrow_mut() = Some(gone);
        // The newer card goes at once (a capture through the overlay, say): the leaving one
        // stays for the rest of its leave.
        let kept = Preview::rest(Some(newer)).expect("the leave goes on");
        assert!(newer_shared.hwnd.get().is_none(), "the newer card went");
        assert!(kept.is_open());
        assert!(kept.frame_waits().is_some(), "its leave needs frames");
        kept.on_frame(None, None);
        assert!(kept.is_open(), "still leaving");
        began(&shared, CARD_MOTION.leave);
        kept.on_frame(None, None);
        assert!(!kept.is_open(), "gone once its leave ends");
        assert!(Preview::rest(Some(kept)).is_none());
        assert_eq!(*got.borrow(), vec![PreviewAction::Open], "reported once");
        // SAFETY: our windows, on this thread.
        unsafe {
            DestroyWindow(hwnd).unwrap();
            DestroyWindow(newer_hwnd).unwrap();
        }
    }

    /// A capture's overlay about to show over the card holds its window above its own (its
    /// frozen picture leaves the card out) while the card leaves for good: `Dismissed` at
    /// once, the pointer going through it, nothing more at the leave's end, and the window
    /// given back as it hides.
    #[test]
    fn a_capture_s_overlay_holds_the_card_while_it_leaves_for_good() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GW_OWNER, GetWindow, WINDOW_EX_STYLE, WS_POPUP,
        };
        let renderer = Renderer::new(Backend::Software).unwrap();
        let (shared, got) = hidden_card(true, Some(&renderer));
        let hwnd = shared.hwnd.get().unwrap();
        // SAFETY: a hidden window of a system class, on this thread.
        let overlay = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        // SAFETY: a plain query of our window; an unowned one gives an error.
        let owner = |h: HWND| unsafe { GetWindow(h, GW_OWNER) }.ok();
        let preview = Preview::of(Rc::clone(&shared));
        let bounds = Rect {
            left: -10,
            top: -10,
            right: 1000,
            bottom: 1000,
        };
        preview.cover(&[(overlay.0 as isize, bounds)]);
        assert_eq!(*got.borrow(), vec![PreviewAction::Dismissed]);
        assert_eq!(owner(hwnd), Some(overlay));
        assert!(transient::is_lent(hwnd));
        assert!(goes_through(hwnd));
        assert!(matches!(shared.inner.borrow().phase, Phase::Leaving { .. }));
        preview.cover(&[(overlay.0 as isize, bounds)]);
        assert_eq!(got.borrow().len(), 1, "covered once");

        began(&shared, CARD_MOTION.leave);
        preview.on_frame(None, Some(&renderer));
        assert!(!preview.is_open());
        assert_eq!(
            *got.borrow(),
            vec![PreviewAction::Dismissed],
            "nothing more"
        );
        assert_eq!(owner(hwnd), None, "given back as it hides");
        assert!(!transient::is_lent(hwnd));
        assert!(!goes_through(hwnd));
        assert!(shared.slot.borrow().is_some(), "waits for the next card");
        drop(preview);
        shared.slot.borrow_mut().take();
        // SAFETY: our window, on this thread.
        unsafe { DestroyWindow(overlay) }.unwrap();
    }

    /// The picture made on the worker thread, coming in once the card shows, fades in over
    /// [`PREVIEW_BLEND`] rather than appearing in one frame.
    #[test]
    fn a_late_picture_fades_in() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let renderer = Renderer::new(Backend::Software).unwrap();
        let (shared, _) = hidden_card(true, None);
        let hwnd = shared.hwnd.get().unwrap();
        let (tx, rx) = mpsc::sync_channel(1);
        let mut small = Bitmap::new(Size { w: 32, h: 18 });
        small.bgra.fill(0x80);
        tx.send(small).unwrap();
        let mut inner = shared.inner.borrow_mut();
        inner.coming = Some(rx);
        assert_eq!(
            tick(&mut inner, hwnd, Some(&renderer), &shared.stay_timer),
            None
        );
        assert!(inner.thumb.is_some());
        let since = inner.picture_since.expect("it fades in");
        assert!(needs_frame(&inner));
        inner.picture_since = since.checked_sub(PREVIEW_BLEND);
        assert_eq!(
            tick(&mut inner, hwnd, Some(&renderer), &shared.stay_timer),
            None
        );
        assert_eq!(inner.picture_since, None, "in once the blend is over");
        assert!(!needs_frame(&inner));
        drop(inner);
        drop(shared);
        // SAFETY: our window, on this thread.
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn a_quit_card_waits_for_a_visible_present_before_acknowledgement() {
        for alpha in [0, 1, 128, 255] {
            for dismissed in [true, false] {
                for painted in [true, false] {
                    for end in [None, Some(&FrameEnd::PaintFailed), Some(&FrameEnd::Left)] {
                        let (tx, rx) = mpsc::channel();
                        let pending = Cell::new(Some(tx));
                        confirm_visible(&pending, dismissed, alpha, painted, end);
                        let seen = rx.try_recv().is_ok();
                        assert_eq!(seen, painted && alpha != 0 && !dismissed && end.is_none());
                        if !dismissed && end.is_none() {
                            confirm_visible(&pending, false, 255, true, None);
                            assert_eq!(rx.try_recv().is_ok(), !seen);
                        }
                        drop(pending);
                        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
                    }
                }
            }
        }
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

    #[test]
    fn only_a_tracked_hover_pauses_the_stay() {
        let mut hovered = false;
        assert!(!begin_hover(&mut hovered, || false));
        assert!(!hovered);
        assert!(begin_hover(&mut hovered, || true));
        assert!(hovered);
        let mut asked = false;
        assert!(!begin_hover(&mut hovered, || {
            asked = true;
            true
        }));
        assert!(!asked);
        assert!(hovered);
    }

    #[test]
    fn old_waits_cannot_fire_a_new_stay_or_tip_on_the_same_window() {
        let stay = CardTimer::default();
        let tip = CardTimer::default();
        assert!(!stay.matches(0));
        let old = stay.reserve();
        let hover = tip.reserve();
        let current = stay.reserve();
        assert!(!stay.matches(old));
        assert!(!stay.matches(hover));
        assert!(!tip.matches(current));
        assert!(tip.matches(hover));
        assert!(stay.matches(current));
        let replacement = CardTimer::default();
        let next = replacement.reserve();
        assert!(!replacement.matches(hover));
        assert!(!replacement.matches(current));
        assert!(replacement.matches(next));
    }

    #[test]
    fn a_refused_timer_still_respects_its_wait_and_can_be_cancelled() {
        let timer = CardTimer::default();
        let id = timer.reserve();
        let now = Instant::now();
        let due = now + Duration::from_secs(4);
        timer.fallback.set(Some(due));
        assert_eq!(timer.fallback_due(|| now), None);
        assert_eq!(timer.fallback_due(|| due), Some(id));
        timer.cancel(HWND::default());
        assert_eq!(timer.fallback_due(|| due), None);
        assert!(!timer.matches(id));
    }
}
