//! The bar of a scrolling capture, in a window of its own: the record bar's twin
//! (`snip_render::scroll_bar`) in a transient window of the kit, so Windows gives it its
//! material, rounded corners, border and shadow. It sits by the part where the record bar
//! sits by a recording's zone, is left out of captures like every transient window, and
//! takes focus only in the waiting frame. Once started the page keeps the focus.
//!
//! It enters and leaves with the bars' popup motion ([`BAR`]: a fade and an 8 DIP slide from
//! the part's side), by moving and fading the window on the compositor's clock, never
//! repainting for it. It is painted whole whenever the height changes. As on the
//! record bar, a hover blends in and out
//! ([`BarAnimations`]) and a button shows pressed while the mouse button is down on it.
//!
//! While it shows it also hears the mouse wheel (raw input, wherever the focus is): a turn
//! of the user's own wheel with the pointer over the part is the user taking over. Facet's
//! own moves are not input and never arrive here.
//!
//! As on the record bar, a button's tooltip shows in a layer of its own once the pointer
//! has rested on it for Windows' hover time, and Narrator is told the bar's name, the button
//! the pointer reaches and any message from the run. While the frame waits,
//! keyboard navigation belongs to the bar only for as long as it has focus.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use snip_geometry::{Point, Rect, dip_to_px};
use snip_render::contrast::accent_for_theme;
use snip_render::window::transient::{self, Frame, Host, Placement};
use snip_render::{
    BAR, Backdrop, Bar, BarAnimations, BarResponse, ControlId, ControlState, Presence, Renderer,
    SCROLL_BAR_NAME, ScrollBarState, ScrollBarView, Surface, TIP, TOOLBAR_SLIDE_DIP, Tooltip,
    paint_scroll_bar, paint_tooltip_with, scroll_bar, tooltip_for,
};
use snip_win::announce::{self, Description, Urgency};
use snip_win::{WinError, animations_enabled, is_dark_mode};
use tracing::warn;
use windows::Win32::Foundation::POINT;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::{ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_TOOLBAR};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICE_FLAGS, RAWINPUTHEADER,
    RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, EVENT_OBJECT_NAMECHANGE, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW,
    KillTimer, SetTimer, SetWindowLongPtrW, WM_INPUT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_NCDESTROY, WM_TIMER,
};
use windows::core::{PCWSTR, w};

use crate::scroll_layer::Layer;
use crate::win_input::client_point;

/// The timer of the pointer's rest on a button, before its tooltip shows.
const TIMER_TIP: usize = 1;
const TIMER_FRAME: usize = 2;
/// How far a tooltip's window reaches past its panel, for its shadow, in DIPs. The record
/// bar's.
const TIP_REACH_DIP: f32 = 16.0;

/// What Narrator is told about the bar's window: a name, an MSAA role and state flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Described {
    /// The name read out.
    pub name: &'static str,
    /// `ROLE_SYSTEM_*`.
    pub role: u32,
    /// `STATE_SYSTEM_*` flags.
    pub state: u32,
}

/// Narrator hears the button under the pointer, or the toolbar itself.
pub(crate) fn described(over: Option<ControlId>) -> Described {
    let button = |name| Described {
        name,
        role: ROLE_SYSTEM_PUSHBUTTON,
        state: 0,
    };
    match over {
        Some(ControlId::RecStart) => button("Start"),
        Some(ControlId::ScrollDone) => button("Done"),
        Some(ControlId::Close) => button("Cancel"),
        _ => Described {
            name: SCROLL_BAR_NAME,
            role: ROLE_SYSTEM_TOOLBAR,
            state: 0,
        },
    }
}

/// The button under `p` for its tooltip and for Narrator; the height slot is none.
pub(crate) fn tip_target(bar: &Bar, p: Point) -> Option<ControlId> {
    bar.controls
        .iter()
        .find(|c| action_of(c.id).is_some() && c.rect.contains(p))
        .map(|c| c.id)
}

const CLASS: PCWSTR = w!("snip.scrollbar");
/// `snip_render::SCROLL_BAR_NAME`, as a wide string.
const NAME: PCWSTR = w!("Scrolling capture toolbar");

/// What a click on the bar asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarAction {
    Start,
    CheckFrame,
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
        ControlId::RecStart => Some(BarAction::Start),
        ControlId::ScrollDone => Some(BarAction::Done),
        ControlId::Close => Some(BarAction::Cancel),
        _ => None,
    }
}

fn start_layout(zone: Rect, area: Rect, scale: u32) -> (Bar, Rect) {
    let bar = snip_render::scroll_start_bar(zone, area, scale);
    let r = bar.rect;
    (bar.translate(-r.left, -r.top), r)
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
    framing: bool,
    focus: Option<ControlId>,
    armed: Option<u16>,
    zone: Rect,
    area: Rect,
    scale: u32,
    dark: bool,
    surface: Surface,
    /// `TrackMouseEvent` will tell when the pointer leaves.
    tracking: bool,
    /// Where the pointer is over the bar, in its coordinates.
    pointer: Option<Point>,
    /// The button the left button went down on: it shows pressed.
    pressed: Option<ControlId>,
    /// The buttons' blends from one look to the next.
    anims: BarAnimations,
    /// A blend ran at the last frame: one more paint shows its end.
    blending: bool,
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
    /// The button the pointer rests on, for its tooltip and for Narrator.
    rest: Option<ControlId>,
    /// The pointer has rested there for Windows' hover time: the tooltip shows at the next
    /// frame.
    tip_due: bool,
    /// The tooltip (in its window's coordinates) and its window, once one has shown.
    tip: Option<(Tooltip, Layer)>,
    /// The tooltip fades in and out as every tooltip does.
    tip_presence: Presence,
    /// The tooltip must be painted once more, now that its window shows.
    tip_stale: bool,
    tip_backdrop: Backdrop,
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
        Self::open(renderer, zone, Some(state), on_action)
    }

    pub(crate) fn before_start(
        renderer: &Renderer,
        zone: Rect,
        on_action: impl Fn(BarAction) + 'static,
    ) -> Result<Self, WinError> {
        Self::open(renderer, zone, None, on_action)
    }

    fn open(
        renderer: &Renderer,
        zone: Rect,
        state: Option<ScrollBarState>,
        on_action: impl Fn(BarAction) + 'static,
    ) -> Result<Self, WinError> {
        let (area, scale) = transient::work_area_for(zone)?;
        let framing = state.is_none();
        let state = state.unwrap_or(ScrollBarState {
            height: 0,
            max_height: 0,
        });
        let (bar, rect) = if framing {
            start_layout(zone, area, scale)
        } else {
            layout(zone, area, scale, &state)
        };
        let dark = is_dark_mode();
        let above = from_above(rect, zone);
        let mut presence = Presence::new(BAR, animations_enabled());
        let now = Instant::now();
        presence.set(true, now);
        let (opacity, slide) = presence
            .at(now)
            .map_or((1.0, 1.0), |a| (a.opacity, a.slide));
        let placed = placement(opacity, slide, above, rect.top, scale);
        let mut anims = BarAnimations::new(animations_enabled());
        anims.bar_at_once(&bar);
        // The looks the first change blends from.
        anims.update(&bar, None, now);
        let mut host = Host::new(renderer, CLASS, NAME, Some(wndproc), rect, false)?;
        // On error, dropping `host` destroys the window.
        let surface = host.place(rect.translate(0, placed.y - rect.top), opacity, NAME, dark)?;
        let hwnd = host.hwnd();
        let shared = Rc::new(Shared {
            inner: RefCell::new(Inner {
                host,
                bar,
                state,
                framing,
                focus: None,
                armed: None,
                zone,
                area,
                scale,
                dark,
                surface,
                tracking: false,
                pointer: None,
                pressed: None,
                anims,
                blending: false,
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
                rest: None,
                tip_due: false,
                tip: None,
                tip_presence: Presence::new(TIP, animations_enabled()),
                tip_stale: false,
                tip_backdrop: Backdrop::new(0.0),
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
            paint(&mut inner, now)?;
        }
        if framing {
            crate::overlay_window::set_no_activate(hwnd, false);
        }
        transient::show(hwnd);
        if announce::clients_listening() {
            let d = described(None);
            announce::describe(hwnd, &description(&d), None);
        }
        // The user's wheel from here on, wherever the focus is. Without it the run still
        // notices a move it did not ask for.
        if framing {
            bar.take_focus();
            // SAFETY: our own window. Its destruction also cancels this timer.
            if unsafe { SetTimer(Some(hwnd), TIMER_FRAME, 200, None) } == 0 {
                return Err(WinError::new("scroll: cannot watch the frame", 0));
            }
        } else if set_raw_mouse(RIDEV_INPUTSINK, hwnd) {
            bar.shared.inner.borrow_mut().listening = true;
        } else {
            warn!("scroll bar: raw mouse input not registered");
        }
        Ok(bar)
    }

    pub(crate) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    fn take_focus(&self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
        use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
        // SAFETY: the live Start window, on its own thread. Never steal the
        // foreground back from the page on timer ticks or ordinary repaints.
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
            if GetFocus() != self.hwnd {
                warn!("scroll: Start did not get focus, click the bar to focus it");
            }
        }
    }

    pub(crate) fn follow(&self, zone: Rect) -> Result<(), WinError> {
        let mut i = self.shared.inner.borrow_mut();
        let (bar, rect) = start_layout(zone, i.area, i.scale);
        let dark = i.dark;
        i.surface = i.host.place(rect, 1., NAME, dark)?;
        i.zone = zone;
        i.anims.bar_at_once(&bar);
        i.bar = bar;
        i.origin = Point {
            x: rect.left,
            y: rect.top,
        };
        i.above = from_above(rect, zone);
        i.placed = Placement {
            alpha: 255,
            y: rect.top,
        };

        changed(&mut i, Instant::now());
        Ok(())
    }

    /// Shows `state`: the height so far. The bar keeps its place and size.
    pub(crate) fn update(&self, state: ScrollBarState) {
        let Ok(mut inner) = self.shared.inner.try_borrow_mut() else {
            return;
        };
        if inner.state == state {
            return;
        }
        inner.state = state;
        relay(&mut inner);
        changed(&mut inner, Instant::now());
    }

    /// Reads one of the run's lines out to Narrator (the toast shows it, and a toast is
    /// not read by itself).
    pub(crate) fn say(&self, line: &str) {
        if announce::clients_listening() {
            announce::announce(self.hwnd, line, Urgency::Polite);
        }
    }

    /// Starts its leave; the window hides itself at the end ([`ScrollBar::is_open`]).
    pub(crate) fn leave(&self) {
        if let Ok(mut inner) = self.shared.inner.try_borrow_mut() {
            let now = Instant::now();
            inner.presence.set(false, now);
            if inner.framing {
                crate::overlay_window::set_no_activate(self.hwnd, true);
                // SAFETY: this window owns the preview timer.
                let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_FRAME) };
            }
            release(&mut inner);
            rest_on(&mut inner, self.hwnd, None, now);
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

    /// One frame: the window's place and opacity, a paint that was owed, and the tooltip
    /// (`renderer` makes its window the first time).
    pub(crate) fn on_frame(&self, signalled: Option<HANDLE>, renderer: Option<&Renderer>) {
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
        // While a button blends every frame is painted, and one more for its end.
        let blending = inner.anims.running(now);
        let was_blending = std::mem::replace(&mut inner.blending, blending);
        if (std::mem::take(&mut inner.stale) || blending || was_blending)
            && let Err(e) = paint(&mut inner, now)
        {
            warn!("scroll bar: cannot paint: {e}");
        }
        if let Err(e) = tip_frame(&mut inner, renderer, now) {
            warn!("scroll bar: no tooltip: {e}");
            inner.tip = None;
        }
        let (opacity, slide) = match inner.presence.at(now) {
            Some(a) => (a.opacity, a.slide),
            None if inner.presence.shown() => (1.0, 1.0),
            None => {
                // Left: the window hides, and waits for its owner to drop it.
                inner.gone = true;
                inner.tip = None;
                inner.host.hide();
                return;
            }
        };
        let to = placement(opacity, slide, inner.above, inner.origin.y, inner.scale);
        transient::apply_placement(self.hwnd, inner.origin.x, inner.placed, to);
        inner.placed = to;
    }
}

/// Whether the bar moves, has just left, blends a button, or owes a paint, its own or its
/// tooltip's.
fn needs_frame(inner: &Inner, now: Instant) -> bool {
    !inner.gone
        && (inner.stale
            || inner.blending
            || inner.anims.running(now)
            || inner.presence.at(now).is_some()
            || !inner.presence.shown()
            || inner.tip_due
            || inner.tip_stale
            || inner.tip_presence.at(now).is_some())
}

fn description(d: &Described) -> Description<'static> {
    Description {
        name: d.name,
        role: d.role,
        state: d.state,
    }
}

/// The pointer rests on the button `over` now (`None`: on none, or it left, or a button
/// went down): the tooltip of the one before goes, the new one's wait for Windows' hover
/// time starts, and Narrator is told the button, as the record bar tells its focused one.
fn rest_on(inner: &mut Inner, hwnd: HWND, over: Option<ControlId>, now: Instant) {
    if inner.rest == over {
        return;
    }
    inner.rest = over;
    inner.tip_due = false;
    inner.tip_presence.set(false, now);
    // SAFETY: our window and timer; killing one that is not set only fails.
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_TIP) };
    if over.is_some() {
        let ms = snip_win::mouse_hover_time().as_millis();
        // SAFETY: our window and timer.
        unsafe {
            SetTimer(
                Some(hwnd),
                TIMER_TIP,
                u32::try_from(ms).unwrap_or(400),
                None,
            )
        };
    }
    if announce::clients_listening() {
        let d = described(over);
        announce::describe(hwnd, &description(&d), Some(EVENT_OBJECT_NAMECHANGE));
    }
}

/// The tooltip: made and shown once the pointer has rested for the hover time, faded in
/// and out, in a layer of its own beside the bar. As the record bar's.
fn tip_frame(inner: &mut Inner, renderer: Option<&Renderer>, now: Instant) -> Result<(), WinError> {
    if std::mem::take(&mut inner.tip_due)
        && let Some(id) = inner.rest
        && let Some(renderer) = renderer
    {
        let screen_bar = inner.bar.translate(inner.origin.x, inner.origin.y);
        if let Some(t) = tooltip_for(&screen_bar, id, inner.area) {
            let reach = dip_to_px(TIP_REACH_DIP, inner.scale);
            let window = Rect {
                left: t.rect.left - reach,
                top: t.rect.top - reach,
                right: t.rect.right + reach,
                bottom: t.rect.bottom + reach,
            };
            let mut layer = match inner.tip.take() {
                Some((_, mut l)) if l.usable_with(renderer) => {
                    l.place(window)?;
                    l
                }
                _ => Layer::new(renderer, w!("Facet tooltip"), window)?,
            };
            let local = Tooltip {
                rect: t.rect.translate(-window.left, -window.top),
                ..t
            };
            let (dark, scale, backdrop) = (inner.dark, inner.scale, &inner.tip_backdrop);
            layer.paint(|p| paint_tooltip_with(p, &local, dark, scale, 1.0, backdrop))?;
            inner.tip = Some((local, layer));
            inner.tip_stale = false;
            inner.tip_presence.set(true, now);
        }
    }
    let opacity = match inner.tip_presence.at(now) {
        Some(a) => a.opacity,
        None if inner.tip_presence.shown() => 1.0,
        None => 0.0,
    };
    let (dark, scale) = (inner.dark, inner.scale);
    let Inner {
        tip,
        tip_stale,
        tip_backdrop,
        ..
    } = inner;
    if let Some((local, layer)) = tip.as_mut() {
        if opacity <= 0.0 {
            layer.hide();
            *tip_stale = false;
        } else {
            if *tip_stale && layer.shown() {
                *tip_stale = false;
                layer.paint(|p| paint_tooltip_with(p, local, dark, scale, 1.0, tip_backdrop))?;
            }
            let first = !layer.shown();
            layer.set_opacity(opacity);
            layer.show();
            if first {
                // Once more at the next frame now that it shows: a swap chain may show
                // nothing of what was presented while its window was hidden.
                *tip_stale = true;
            }
        }
    }
    Ok(())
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

/// Lays the bar out again for the state it shows, with the pointer where it was and the
/// pressed button still pressed.
fn relay(inner: &mut Inner) {
    let (bar, _) = layout(inner.zone, inner.area, inner.scale, &inner.state);
    inner.bar = bar;
    let at = inner.pointer;
    inner.bar.hover(at);
    if let Some(id) = inner.pressed {
        press_look(&mut inner.bar, id);
    }
}

/// Shows the button pressed while the mouse button is down on it.
fn press_look(bar: &mut Bar, id: ControlId) {
    let Some(c) = bar
        .controls
        .iter_mut()
        .find(|c| c.id == id && c.state != ControlState::Disabled)
    else {
        return;
    };
    c.state = ControlState::Pressed;
}

/// Lets the button go, restoring hover if the pointer is still on it.
fn release_look(bar: &mut Bar, id: ControlId, at: Option<Point>) {
    if let Some(c) = bar.controls.iter_mut().find(|c| c.id == id)
        && c.state == ControlState::Pressed
    {
        c.state = ControlState::Normal;
    }
    bar.hover(at);
}

/// Lets go of the pressed button, if one is.
fn release(inner: &mut Inner) -> Option<ControlId> {
    let id = inner.pressed.take()?;
    let at = inner.pointer;
    release_look(&mut inner.bar, id, at);
    changed(inner, Instant::now());
    Some(id)
}

/// The bar looks different now (a hover, a press, another state): its buttons blend into
/// the new look over the next frames.
fn changed(inner: &mut Inner, now: Instant) {
    inner.anims.update(&inner.bar, None, now);
    inner.stale = true;
}

fn paint(inner: &mut Inner, now: Instant) -> Result<(), WinError> {
    let motion = inner.anims.motion(now);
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
        focus: inner.focus,
        motion: &motion,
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
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, MA_ACTIVATE, WM_MOUSEACTIVATE, WS_EX_NOACTIVATE,
    };
    // The running bar keeps the transient host's default behaviour.
    if msg == WM_MOUSEACTIVATE
        // SAFETY: reading the style of the window handling its own activation.
        && unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } & WS_EX_NOACTIVATE.0 as isize == 0
    {
        return LRESULT(MA_ACTIVATE as isize);
    }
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
    let (handled, action) = handle(&shared, hwnd, msg, wp.0, lp);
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
fn handle(
    shared: &Shared,
    hwnd: HWND,
    msg: u32,
    wp: usize,
    lp: LPARAM,
) -> (bool, Option<BarAction>) {
    let Ok(mut inner) = shared.inner.try_borrow_mut() else {
        return (false, None);
    };
    if !inner.presence.shown() {
        // Leaving: nothing can be pressed any more.
        return (false, None);
    }
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_SETFOCUS,
    };
    match msg {
        WM_SETFOCUS | WM_KILLFOCUS if inner.framing => {
            inner.armed = None;
            let focus = (msg == WM_SETFOCUS).then_some(ControlId::RecStart);
            inner.focus = focus;
            let now = Instant::now();
            rest_on(&mut inner, hwnd, focus, now);
            changed(&mut inner, now);
            (false, None)
        }
        WM_KEYDOWN | WM_KEYUP if inner.framing && inner.focus.is_some() => {
            let vk = wp as u16;
            if msg == WM_KEYUP {
                // Starting on release keeps this Enter's repeats out of the
                // session. A held selection key never arms this bar.
                let action = if inner.armed == Some(vk) {
                    inner.armed = None;
                    inner.focus.and_then(action_of)
                } else {
                    None
                };
                return (true, action);
            }
            if lp.0 & (1 << 30) != 0 {
                return (true, None);
            }
            inner.armed = None;
            match VIRTUAL_KEY(vk) {
                VK_ESCAPE => return (true, Some(BarAction::Cancel)),
                VK_TAB | VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN => {
                    let next = if inner.focus == Some(ControlId::RecStart) {
                        ControlId::Close
                    } else {
                        ControlId::RecStart
                    };
                    inner.focus = Some(next);
                    let now = Instant::now();
                    rest_on(&mut inner, hwnd, Some(next), now);
                    changed(&mut inner, now);
                }
                VK_RETURN | VK_SPACE => inner.armed = Some(vk),
                _ => return (false, None),
            }
            (true, None)
        }
        // Not used up: Windows cleans the report up in its default handling.
        WM_INPUT => {
            // A turn with the pointer on the bar itself moves nothing in the page.
            let bar = inner.bar.rect.translate(inner.origin.x, inner.origin.y);
            let user = wheel_turned(lp) && pointer_over(inner.zone) && !pointer_over(bar);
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
            let over = tip_target(&inner.bar, p);
            let now = Instant::now();
            rest_on(&mut inner, hwnd, over, now);
            if inner.bar.hover(Some(p)) {
                changed(&mut inner, now);
            }
            (true, None)
        }
        WM_TIMER if wp == TIMER_FRAME && inner.framing => (true, Some(BarAction::CheckFrame)),
        WM_TIMER if wp == TIMER_TIP => {
            // SAFETY: our window and timer.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_TIP) };
            // Shown at the next frame, which this asks for.
            inner.tip_due = inner.rest.is_some();
            (true, None)
        }
        WM_MOUSELEAVE => {
            inner.tracking = false;
            inner.pointer = None;
            let now = Instant::now();
            rest_on(&mut inner, hwnd, None, now);
            if release(&mut inner).is_none() && inner.bar.hover(None) {
                changed(&mut inner, now);
            }
            (true, None)
        }
        WM_LBUTTONDOWN => {
            inner.armed = None;
            release(&mut inner);
            inner.pressed = button_at(&inner.bar, client_point(lp));
            if let Some(id) = inner.pressed {
                press_look(&mut inner.bar, id);
                changed(&mut inner, Instant::now());
            }
            // A press takes the tooltip away, as on every bar; Narrator keeps the button.
            inner.tip_due = false;
            inner.tip_presence.set(false, Instant::now());
            // SAFETY: our window and timer; killing one that is not set only fails.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_TIP) };
            (true, None)
        }
        WM_LBUTTONUP => {
            let p = client_point(lp);
            let pressed = release(&mut inner);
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
    use snip_render::Motion;
    use std::time::Duration;

    fn state(height: u32) -> ScrollBarState {
        ScrollBarState {
            height,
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
        let (bar, rect) = layout(zone, area, 100, &state(1200));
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
        assert_eq!(at(ControlId::ScrollDone), Some(BarAction::Done));
        assert_eq!(at(ControlId::Close), Some(BarAction::Cancel));
        assert_eq!(at(ControlId::ScrollHeight), None);
    }

    #[test]
    fn scrolling_start_is_named_and_can_be_pressed() {
        let bounds = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let (mut bar, _) = start_layout(bounds, bounds, 150);
        assert_eq!(
            bar.controls.iter().map(|c| c.id).collect::<Vec<_>>(),
            [
                ControlId::RecZoneSize(bounds.size()),
                ControlId::Close,
                ControlId::RecStart
            ]
        );
        assert_eq!(bar.controls[1].tooltip, "Cancel (Esc)");
        assert_eq!(bar.controls[2].tooltip, "Start (Enter)");
        for c in &bar.controls {
            let at = crate::scroll_pick::middle(c.rect);
            assert_eq!(tip_target(&bar, at), button_at(&bar, at));
        }
        assert_eq!(action_of(ControlId::RecStart), Some(BarAction::Start));
        assert_eq!(described(Some(ControlId::RecStart)).name, "Start");
        for i in [2, 1] {
            let id = bar.controls[i].id;
            let at = crate::scroll_pick::middle(bar.controls[i].rect);
            assert_eq!(button_at(&bar, at), Some(id));
            assert!(matches!(bar.click(at), BarResponse::Activated(got) if got == id));
        }
    }

    #[test]
    fn narrator_is_told_the_buttons_and_the_toolbar() {
        assert_eq!(described(Some(ControlId::ScrollDone)).name, "Done");
        assert_eq!(described(Some(ControlId::Close)).name, "Cancel");
        for over in [None, Some(ControlId::ScrollHeight)] {
            let d = described(over);
            assert_eq!((d.name, d.role), (SCROLL_BAR_NAME, ROLE_SYSTEM_TOOLBAR));
        }
    }

    /// Every button has a tooltip and the slot has none; Cancel and Done name their keys.
    #[test]
    fn every_button_has_a_tooltip_and_the_keys_are_named() {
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
        let (bar, rect) = layout(zone, area, 100, &state(1200));
        let on_screen = bar.translate(rect.left, rect.top);
        let centre = |id| {
            let r = bar.controls.iter().find(|c| c.id == id).map(|c| c.rect);
            r.map(|r| Point {
                x: (r.left + r.right) / 2,
                y: (r.top + r.bottom) / 2,
            })
        };
        let tip = |id| {
            centre(id)
                .and_then(|p| tip_target(&bar, p))
                .and_then(|id| tooltip_for(&on_screen, id, area))
                .map(|t| t.text.into_owned())
        };
        assert_eq!(tip(ControlId::Close).as_deref(), Some("Cancel (Esc)"));
        assert_eq!(tip(ControlId::ScrollDone).as_deref(), Some("Done (Enter)"));
        assert_eq!(tip(ControlId::ScrollHeight), None);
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

    /// As on the record bar: a button shows pressed while the mouse button is down on it
    /// and goes back to what it was on release. A change of look
    /// blends instead of jumping.
    #[test]
    fn a_button_shows_pressed_and_its_look_blends() {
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
        let (mut bar, _) = layout(zone, area, 100, &state(1200));
        let look = |bar: &Bar, id| bar.controls.iter().find(|c| c.id == id).map(|c| c.state);
        // Done is a plain button: pressed, then under the pointer that is still on it.
        let centre = bar
            .controls
            .iter()
            .find(|c| c.id == ControlId::ScrollDone)
            .map(|c| Point {
                x: (c.rect.left + c.rect.right) / 2,
                y: (c.rect.top + c.rect.bottom) / 2,
            });
        press_look(&mut bar, ControlId::ScrollDone);
        assert_eq!(
            look(&bar, ControlId::ScrollDone),
            Some(ControlState::Pressed)
        );
        release_look(&mut bar, ControlId::ScrollDone, centre);
        assert_eq!(
            look(&bar, ControlId::ScrollDone),
            Some(ControlState::Hovered)
        );
        // From hovered to plain the button blends for a moment, then rests.
        let start = Instant::now();
        let mut anims = BarAnimations::new(true);
        anims.bar_at_once(&bar);
        anims.update(&bar, None, start);
        assert!(!anims.running(start));
        bar.hover(None);
        anims.update(&bar, None, start);
        let soon = start + Duration::from_millis(20);
        assert!(anims.running(soon));
        assert_ne!(anims.motion(soon), Motion::SETTLED);
        let later = start + Duration::from_secs(2);
        assert!(!anims.running(later));
        // With Windows' animations off nothing blends.
        let mut still = BarAnimations::new(false);
        still.bar_at_once(&bar);
        still.update(&bar, None, start);
        bar.hover(centre);
        still.update(&bar, None, start);
        assert!(!still.running(soon));
    }
}
