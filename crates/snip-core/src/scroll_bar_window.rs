//! The bar of a scrolling capture, in a window of its own: the record bar's twin
//! (`snip_render::scroll_bar`) in a transient window of the kit, so Windows gives it its
//! material, rounded corners, border and shadow. It sits by the part where the record bar
//! sits by a recording's zone, is left out of captures like every transient window, and
//! never takes the focus: a click on a button leaves the focus in the page being scrolled.
//!
//! It enters and leaves with the bars' popup motion ([`BAR`]: a fade and an 8 DIP slide from
//! the part's side), by moving and fading the window on the compositor's clock, never
//! repainting for it. It is painted whole whenever what it shows changes (the height, who
//! scrolls, a hover).
//!
//! While it shows it also hears the mouse wheel (raw input, wherever the focus is): a turn
//! of the user's own wheel with the pointer over the part is the user taking over. Facet's
//! own moves are not input and never arrive here.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use snip_geometry::{Point, Rect};
use snip_render::contrast::accent_for_theme;
use snip_render::window::transient::{self, Frame, Host, Placement};
use snip_render::{
    BAR, Bar, BarResponse, ControlId, Motion, Presence, Renderer, ScrollBarState, ScrollBarView,
    Surface, TOOLBAR_SLIDE_DIP, paint_scroll_bar, scroll_bar,
};
use snip_win::{WinError, animations_enabled, is_dark_mode};
use tracing::warn;
use windows::Win32::Foundation::POINT;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER,
    RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, SetWindowLongPtrW, WM_INPUT,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY,
};
use windows::core::{PCWSTR, w};

use crate::win_input::client_point;

const CLASS: PCWSTR = w!("snip.scrollbar");
/// `snip_render::SCROLL_BAR_NAME`, as a wide string.
const NAME: PCWSTR = w!("Scrolling capture toolbar");

/// What a click on the bar asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarAction {
    /// The Auto switch.
    ToggleAuto,
    /// Done.
    Done,
    /// The cross.
    Cancel,
    /// The user's own wheel turned with the pointer over the part.
    UserScrolled,
}

/// HID usage page "generic desktop" and usage "mouse", for raw input.
const USAGE_PAGE_GENERIC: u16 = 0x01;
const USAGE_MOUSE: u16 = 0x02;
/// `RI_MOUSE_WHEEL`: the report carries a wheel turn.
const RI_MOUSE_WHEEL: u16 = 0x0400;

/// Registers raw mouse input for `target` whatever window has the focus, or removes the
/// registration (`target` none); true when Windows took it.
fn set_raw_mouse(flags: RAWINPUTDEVICE_FLAGS, target: HWND) -> bool {
    let device = RAWINPUTDEVICE {
        usUsagePage: USAGE_PAGE_GENERIC,
        usUsage: USAGE_MOUSE,
        dwFlags: flags,
        hwndTarget: target,
    };
    // SAFETY: one live, fully set structure, with its size.
    unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok()
}

/// Whether the `WM_INPUT` of `lp` is a mouse report with a wheel turn.
fn wheel_turned(lp: LPARAM) -> bool {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: `lp` is the WM_INPUT's handle, valid while its message is handled; `raw` is a
    // live buffer of `size` bytes, large enough for a mouse report.
    let read = unsafe {
        GetRawInputData(
            HRAWINPUT(lp.0 as *mut _),
            RID_INPUT,
            Some((&raw mut raw).cast()),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == u32::MAX || read == 0 || raw.header.dwType != RIM_TYPEMOUSE.0 {
        return false;
    }
    // SAFETY: a mouse report (checked above) fills the union's `mouse`, whose button
    // fields are plain integers in either view.
    let flags = unsafe { raw.data.mouse.Anonymous.Anonymous.usButtonFlags };
    flags & RI_MOUSE_WHEEL != 0
}

/// Whether the pointer is over `zone` now.
fn pointer_over(zone: Rect) -> bool {
    let mut at = POINT::default();
    // SAFETY: writes the pointer's position into a live local.
    unsafe { GetCursorPos(&raw mut at) }.is_ok() && zone.contains(Point { x: at.x, y: at.y })
}

/// The action of a bar button, if it has one.
pub(crate) fn action_of(id: ControlId) -> Option<BarAction> {
    match id {
        ControlId::ScrollAuto => Some(BarAction::ToggleAuto),
        ControlId::ScrollDone => Some(BarAction::Done),
        ControlId::Close => Some(BarAction::Cancel),
        _ => None,
    }
}

/// The bar for the part `zone` on the monitor whose work area is `area`, in the window's
/// own coordinates, and the window's rectangle on the virtual desktop.
pub(crate) fn layout(zone: Rect, area: Rect, scale: u32, state: &ScrollBarState) -> (Bar, Rect) {
    let on_screen = scroll_bar(zone, area, scale, state);
    let rect = on_screen.rect;
    (on_screen.translate(-rect.left, -rect.top), rect)
}

/// Whether a bar at `rect` comes from above: it sits under the part's middle. As the
/// record bar's.
pub(crate) fn from_above(rect: Rect, zone: Rect) -> bool {
    i64::from(rect.top) + i64::from(rect.bottom) >= i64::from(zone.top) + i64::from(zone.bottom)
}

/// Where the window is and how opaque, for the motion's `opacity` and `slide` (1.0 at
/// rest), with its rest place's top at `rest_y`: up to [`TOOLBAR_SLIDE_DIP`] towards the
/// part's side it comes from.
pub(crate) fn placement(
    opacity: f32,
    slide: f32,
    above: bool,
    rest_y: i32,
    scale: u32,
) -> Placement {
    let dir = if above { -1.0 } else { 1.0 };
    let frame = Frame {
        opacity,
        offset: dir * (1.0 - slide) * TOOLBAR_SLIDE_DIP,
        done: false,
    };
    Placement::of(&frame, rest_y, scale)
}

struct Inner {
    host: Host,
    /// In the window's own coordinates.
    bar: Bar,
    state: ScrollBarState,
    zone: Rect,
    area: Rect,
    scale: u32,
    dark: bool,
    surface: Surface,
    /// `TrackMouseEvent` will tell when the pointer leaves.
    tracking: bool,
    /// Where the pointer is over the bar, in its coordinates.
    pointer: Option<Point>,
    /// The button the left button went down on.
    pressed: Option<ControlId>,
    /// Entering, shown or leaving.
    presence: Presence,
    /// The window's top-left at rest, on the virtual desktop.
    origin: Point,
    /// Where the window is now and how opaque.
    placed: Placement,
    /// It slides in from above the part's side.
    above: bool,
    /// The content must be painted again at the next frame (once after the window shows:
    /// a swap chain may show nothing of what was presented while its window was hidden).
    stale: bool,
    /// It has left and its window is hidden.
    gone: bool,
    /// Raw mouse input is registered for its window.
    listening: bool,
}

struct Shared {
    inner: RefCell<Inner>,
    on_action: Box<dyn Fn(BarAction)>,
}

/// The scroll bar's window. Dropping it closes the window.
///
/// It belongs to the thread that showed it, which must run a message loop.
pub(crate) struct ScrollBar {
    shared: Rc<Shared>,
    hwnd: HWND,
}

impl ScrollBar {
    /// Shows the bar for the part `zone` (physical pixels on the virtual desktop), saying
    /// `state`. `on_action` is called on this thread for every click on a button.
    pub(crate) fn show(
        renderer: &Renderer,
        zone: Rect,
        state: ScrollBarState,
        on_action: impl Fn(BarAction) + 'static,
    ) -> Result<ScrollBar, WinError> {
        let (area, scale) = transient::work_area_for(zone)?;
        let (bar, rect) = layout(zone, area, scale, &state);
        let dark = is_dark_mode();
        let above = from_above(rect, zone);
        let mut presence = Presence::new(BAR, animations_enabled());
        let now = Instant::now();
        presence.set(true, now);
        let (opacity, slide) = presence
            .at(now)
            .map_or((1.0, 1.0), |a| (a.opacity, a.slide));
        let placed = placement(opacity, slide, above, rect.top, scale);
        let mut host = Host::new(renderer, CLASS, NAME, Some(wndproc), rect, false)?;
        // On error, dropping `host` destroys the window.
        let surface = host.place(rect.translate(0, placed.y - rect.top), opacity, NAME, dark)?;
        let hwnd = host.hwnd();
        let shared = Rc::new(Shared {
            inner: RefCell::new(Inner {
                host,
                bar,
                state,
                zone,
                area,
                scale,
                dark,
                surface,
                tracking: false,
                pointer: None,
                pressed: None,
                presence,
                origin: Point {
                    x: rect.left,
                    y: rect.top,
                },
                placed,
                above,
                stale: true,
                gone: false,
                listening: false,
            }),
            on_action: Box::new(on_action),
        });
        // The window holds one reference from here until it is destroyed.
        let raw = Rc::into_raw(Rc::clone(&shared));
        // SAFETY: our window, on this thread; `raw` stays valid until WM_NCDESTROY takes
        // it back.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) };
        let bar = ScrollBar { shared, hwnd };
        {
            let mut inner = bar.shared.inner.borrow_mut();
            if let Some(target) = inner.host.target_mut() {
                let _ = target.frame_ready();
            }
            paint(&mut inner)?;
        }
        transient::show(hwnd);
        // The user's wheel from here on, wherever the focus is. Without it the run still
        // notices a move it did not ask for.
        if set_raw_mouse(RIDEV_INPUTSINK, hwnd) {
            bar.shared.inner.borrow_mut().listening = true;
        } else {
            warn!("scroll bar: raw mouse input not registered");
        }
        Ok(bar)
    }

    /// Shows `state`: the height so far and who scrolls. The bar keeps its place and size.
    pub(crate) fn update(&self, state: ScrollBarState) {
        let Ok(mut inner) = self.shared.inner.try_borrow_mut() else {
            return;
        };
        if inner.state == state {
            return;
        }
        inner.state = state;
        relay(&mut inner);
        if let Err(e) = paint(&mut inner) {
            warn!("scroll bar: cannot paint: {e}");
        }
    }

    /// Starts its leave; the window hides itself at the end ([`ScrollBar::is_open`]).
    pub(crate) fn leave(&self) {
        if let Ok(mut inner) = self.shared.inner.try_borrow_mut() {
            inner.presence.set(false, Instant::now());
            inner.pressed = None;
            // The run is over: the wheel is nobody's business any more, and the next
            // capture's overlay registers its own.
            if std::mem::take(&mut inner.listening) {
                let _ = set_raw_mouse(RIDEV_REMOVE, HWND::default());
            }
        }
    }

    /// False once it has left.
    pub(crate) fn is_open(&self) -> bool {
        self.shared.inner.try_borrow().is_ok_and(|i| !i.gone)
    }

    /// The compositor's clock while the bar moves or still owes a paint.
    pub(crate) fn frame_waits(&self) -> Option<transient::FrameWaits> {
        let due = self
            .shared
            .inner
            .try_borrow()
            .is_ok_and(|i| needs_frame(&i, Instant::now()));
        due.then(transient::request_frame)
    }

    /// One frame: the window's place and opacity, and a paint that was owed.
    pub(crate) fn on_frame(&self, signalled: Option<HANDLE>) {
        if !transient::is_frame(signalled) {
            return;
        }
        let Ok(mut inner) = self.shared.inner.try_borrow_mut() else {
            return;
        };
        let now = Instant::now();
        if !needs_frame(&inner, now) {
            return;
        }
        if std::mem::take(&mut inner.stale)
            && let Err(e) = paint(&mut inner)
        {
            warn!("scroll bar: cannot paint: {e}");
        }
        let (opacity, slide) = match inner.presence.at(now) {
            Some(a) => (a.opacity, a.slide),
            None if inner.presence.shown() => (1.0, 1.0),
            None => {
                // Left: the window hides, and waits for its owner to drop it.
                inner.gone = true;
                inner.host.hide();
                return;
            }
        };
        let to = placement(opacity, slide, inner.above, inner.origin.y, inner.scale);
        transient::apply_placement(self.hwnd, inner.origin.x, inner.placed, to);
        inner.placed = to;
    }
}

/// Whether the bar moves, has just left, or owes a paint.
fn needs_frame(inner: &Inner, now: Instant) -> bool {
    !inner.gone && (inner.stale || inner.presence.at(now).is_some() || !inner.presence.shown())
}

impl Drop for ScrollBar {
    fn drop(&mut self) {
        // No wheel reports for a window that is going.
        if self
            .shared
            .inner
            .try_borrow_mut()
            .is_ok_and(|mut i| std::mem::take(&mut i.listening))
        {
            let _ = set_raw_mouse(RIDEV_REMOVE, HWND::default());
        }
        // Hidden first, so nothing of it shows while the window is taken down; the window
        // itself goes with the host, when the last reference (the window's own, given back
        // at WM_NCDESTROY) is dropped.
        if let Ok(inner) = self.shared.inner.try_borrow() {
            inner.host.hide();
        }
        // SAFETY: our window, on its own thread. Clearing the slot first means no message
        // reads the pointer after the reference below is given back.
        let raw = unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) } as *const Shared;
        if !raw.is_null() {
            // SAFETY: `raw` came from `Rc::into_raw` in `ScrollBar::show`; the slot is
            // cleared above, so this takes the window's reference back exactly once.
            drop(unsafe { Rc::from_raw(raw) });
        }
    }
}

/// Lays the bar out again for the state it shows, with the pointer where it was.
fn relay(inner: &mut Inner) {
    let (bar, _) = layout(inner.zone, inner.area, inner.scale, &inner.state);
    inner.bar = bar;
    let at = inner.pointer;
    inner.bar.hover(at);
}

fn paint(inner: &mut Inner) -> Result<(), WinError> {
    let Inner {
        host,
        bar,
        state,
        dark,
        surface,
        ..
    } = inner;
    let Some(target) = host.target_mut() else {
        return Ok(());
    };
    let view = ScrollBarView {
        bar,
        state,
        dark: *dark,
        accent: accent_for_theme(*dark),
        surface: *surface,
        focus: None,
        motion: &Motion::SETTLED,
    };
    let mut p = target.begin()?;
    // Clear: Windows' material shows through wherever the bar paints nothing.
    p.clear([0, 0, 0, 0]);
    paint_scroll_bar(&mut p, &view);
    p.finish()?;
    target.present()
}

/// The button under `p` that can be pressed.
fn button_at(bar: &Bar, p: Point) -> Option<ControlId> {
    bar.controls
        .iter()
        .find(|c| c.rect.contains(p))
        .map(|c| c.id)
        .filter(|id| action_of(*id).is_some())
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
        // SAFETY: as above; the last message to this window, after which no message reads
        // the pointer.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        // SAFETY: `raw` came from `Rc::into_raw` in `ScrollBar::show`; this takes back the
        // window's reference exactly once (the slot is cleared, so `Drop` finds none).
        drop(unsafe { Rc::from_raw(raw) });
        // SAFETY: as above.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: the window's reference keeps `raw` alive; one more keeps it alive through
    // this call even if the bar is dropped in it (a click on Done ends the run).
    let shared = unsafe {
        Rc::increment_strong_count(raw);
        Rc::from_raw(raw)
    };
    let (handled, action) = handle(&shared, hwnd, msg, lp);
    if let Some(action) = action {
        (shared.on_action)(action);
    }
    if handled {
        LRESULT(0)
    } else {
        // SAFETY: the default handling, with the message's own arguments.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
}

/// One message: whether it was used, and the action of a finished click.
fn handle(shared: &Shared, hwnd: HWND, msg: u32, lp: LPARAM) -> (bool, Option<BarAction>) {
    let Ok(mut inner) = shared.inner.try_borrow_mut() else {
        return (false, None);
    };
    if !inner.presence.shown() {
        // Leaving: nothing can be pressed any more.
        return (false, None);
    }
    match msg {
        // Not used up: Windows cleans the report up in its default handling.
        WM_INPUT => {
            let user = wheel_turned(lp) && pointer_over(inner.zone);
            (false, user.then_some(BarAction::UserScrolled))
        }
        WM_MOUSEMOVE => {
            if !inner.tracking {
                inner.tracking = true;
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `track` is a live, complete TRACKMOUSEEVENT for our window.
                let _ = unsafe { TrackMouseEvent(&mut track) };
            }
            let p = client_point(lp);
            inner.pointer = Some(p);
            if inner.bar.hover(Some(p))
                && let Err(e) = paint(&mut inner)
            {
                warn!("scroll bar: cannot paint: {e}");
            }
            (true, None)
        }
        WM_MOUSELEAVE => {
            inner.tracking = false;
            inner.pointer = None;
            inner.pressed = None;
            if inner.bar.hover(None)
                && let Err(e) = paint(&mut inner)
            {
                warn!("scroll bar: cannot paint: {e}");
            }
            (true, None)
        }
        WM_LBUTTONDOWN => {
            inner.pressed = button_at(&inner.bar, client_point(lp));
            (true, None)
        }
        WM_LBUTTONUP => {
            let p = client_point(lp);
            let pressed = inner.pressed.take();
            let action = match inner.bar.click(p) {
                BarResponse::Activated(id) if pressed == Some(id) => action_of(id),
                _ => None,
            };
            (true, action)
        }
        _ => (false, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_render::ScrollWho;

    fn state(height: u32, who: ScrollWho) -> ScrollBarState {
        ScrollBarState {
            height,
            who,
            max_height: 30_000,
        }
    }

    /// The window is exactly the bar, and the bar inside it starts at its corner; every
    /// button has its action and the slot has none.
    #[test]
    fn the_window_is_the_bar_and_its_buttons_have_their_actions() {
        let zone = Rect {
            left: 400,
            top: 300,
            right: 1400,
            bottom: 900,
        };
        let area = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let (bar, rect) = layout(zone, area, 100, &state(1200, ScrollWho::Facet));
        assert_eq!((bar.rect.left, bar.rect.top), (0, 0));
        assert_eq!(bar.rect.size(), rect.size());
        assert_eq!(area.intersect(&rect), Some(rect));
        let centre = |id| {
            let r = bar.controls.iter().find(|c| c.id == id).map(|c| c.rect);
            r.map(|r| Point {
                x: (r.left + r.right) / 2,
                y: (r.top + r.bottom) / 2,
            })
        };
        let at = |id| {
            centre(id)
                .and_then(|p| button_at(&bar, p))
                .and_then(action_of)
        };
        assert_eq!(at(ControlId::ScrollAuto), Some(BarAction::ToggleAuto));
        assert_eq!(at(ControlId::ScrollDone), Some(BarAction::Done));
        assert_eq!(at(ControlId::Close), Some(BarAction::Cancel));
        assert_eq!(at(ControlId::ScrollHeight), None);
    }

    /// The bar comes from the part's side: one under the part slides up into place, one
    /// over it slides down, by the bars' 8 DIPs at the scale, and fades with the motion.
    #[test]
    fn the_bar_slides_in_from_the_parts_side() {
        let zone = Rect {
            left: 400,
            top: 300,
            right: 1400,
            bottom: 900,
        };
        let under = Rect {
            left: 600,
            top: 908,
            right: 1000,
            bottom: 956,
        };
        let over = under.translate(0, -700);
        assert!(from_above(under, zone));
        assert!(!from_above(over, zone));
        let slide = snip_geometry::dip_to_px(TOOLBAR_SLIDE_DIP, 150);
        let start = placement(0.0, 0.0, true, 908, 150);
        assert_eq!((start.alpha, start.y), (0, 908 - slide));
        let start = placement(0.0, 0.0, false, 208, 150);
        assert_eq!((start.alpha, start.y), (0, 208 + slide));
        let rest = placement(1.0, 1.0, true, 908, 150);
        assert_eq!((rest.alpha, rest.y), (255, 908));
    }
}
