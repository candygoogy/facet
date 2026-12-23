//! Small windows that float over the desktop for a moment without taking the focus: Core's
//! corner card, "copied" toast and tray menu, and the video helper's windows. Shared here:
//! the window with Windows 11's own material behind it, how it enters and leaves, and the
//! work areas they go in.
//!
//! **The material** is DWM's system backdrop for transient windows (`DWMSBT_TRANSIENTWINDOW`:
//! Desktop Acrylic, Windows 11 22H2 and later), the material of Windows' own flyouts. What
//! it needs, and what this module does for it:
//! - DWM draws a backdrop only for windows with a frame, so the window has `WS_CAPTION`
//!   and answers `WM_NCCALCSIZE` with 0, so its client area covers all of it. The frame is
//!   extended over the whole client area (`DwmExtendFrameIntoClientArea`, margins -1) and
//!   the content is a premultiplied-alpha swap chain composed through DirectComposition
//!   (`WS_EX_NOREDIRECTIONBITMAP`): the material shows wherever the content is clear. The
//!   content paints the capture bar's acrylic layers over it ([`Surface::System`]), so it
//!   is as opaque as the bar; the material gives the blur.
//! - DWM draws the material of a window it takes for inactive as a flat colour, and these
//!   windows are never activated. They keep their frame drawn as active instead
//!   (`WM_NCACTIVATE` with TRUE, without repainting the empty frame).
//! - DWM also gives the window its rounded corners (`DWMWA_WINDOW_CORNER_PREFERENCE`), its
//!   border and its shadow, follows the theme (`DWMWA_USE_IMMERSIVE_DARK_MODE`), and with
//!   "Transparency effects" off draws its own solid colour instead of the material. Its own
//!   show and hide transitions are off: the window fades through its layered opacity
//!   (`WS_EX_LAYERED`, `LWA_ALPHA`), which takes the material, border and shadow along,
//!   and slides by moving.
//!
//! Where the backdrop cannot be set (Windows before 22H2), [`apply_material`] says so and
//! the content paints an opaque surface itself ([`Surface::Solid`]).
//!
//! **Made once.** Making such a window, its DirectComposition target and its swap chain
//! takes the UI thread long enough to stall an animation, so each kind is made once
//! ([`Host`], ahead of its first use) and hidden between uses, waiting in a [`HostSlot`].
//!
//! **Motion without repainting.** The content never changes while a window enters or
//! leaves: it is painted once when the window shows (and again on hover or press), and
//! each animation frame only sets the window's opacity and place ([`Placement`]), which
//! the desktop compositor applies to the material, content, border and shadow together.
//! Moving a DirectComposition visual instead would slide the content off the material,
//! which belongs to the window. With no present to pace them, the frames follow the
//! compositor's own clock ([`FrameClock`]), on a small thread of its own as its
//! documentation asks, so the card and the toast move on the same frames.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use snip_geometry::design::motion::LAND_DIP;
use snip_geometry::{Point, Rect, Size, dip_to_px};
use snip_win::{WinError, on_top};
use tracing::warn;
use windows::Win32::Foundation::{
    COLORREF, E_FAIL, ERROR_CLASS_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT,
    RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::DirectComposition::DCompositionWaitForCompositorClock;
use windows::Win32::Graphics::Dwm::{
    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, INFINITE, SetEvent, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
    WaitForSingleObject,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GWLP_HWNDPARENT,
    GetWindowLongPtrW, HTCLIENT, HWND_TOPMOST, IDC_ARROW, IsWindowVisible, LWA_ALPHA, LoadCursorW,
    MA_NOACTIVATE, RegisterClassExW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOREDRAW, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SendMessageW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, WM_MOUSEACTIVATE, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCHITTEST,
    WNDCLASSEXW, WNDPROC, WS_CAPTION, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use windows::core::{BOOL, Interface, PCWSTR};

use crate::easing::{accelerate, decelerate};
use crate::renderer::{Renderer, Target};
use crate::{
    MOVING_FADE, Surface, TOAST_ENTER_DIP, TOAST_ENTER_FADE, TOAST_ENTER_MOVE, TOAST_LEAVE,
};

/// How a transient window enters and leaves (Fluent motion). Offsets are vertical, in
/// DIPs, positive downwards, from the window's place at rest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion {
    /// Where it enters from; it moves to its place on [`decelerate`] over `enter_move`,
    /// aimed [`LAND_DIP`] past it and stopping there.
    pub enter_offset: f32,
    /// How long the entrance's move takes.
    pub enter_move: Duration,
    /// It fades in linearly over this.
    pub enter_fade: Duration,
    /// Where it leaves to; it moves there on [`accelerate`] over `leave`.
    pub leave_offset: f32,
    /// How long the leave takes.
    pub leave: Duration,
    /// It fades out evenly over this (on accelerate a fade hangs, then snaps), and is gone
    /// once it has.
    pub leave_fade: Duration,
}

/// The corner card: it enters as the toast does, a [`TOAST_ENTER_DIP`] rise over
/// [`TOAST_ENTER_MOVE`] with a [`TOAST_ENTER_FADE`] fade in (one entrance for the two; the card's
/// own 16 DIP, 333 ms and 200 ms were outside the table). It drops 8 DIPs over 167 ms as it
/// leaves, so its fade out is [`MOVING_FADE`] too.
pub const CARD_MOTION: Motion = Motion {
    enter_offset: TOAST_ENTER_DIP,
    enter_move: TOAST_ENTER_MOVE,
    enter_fade: TOAST_ENTER_FADE,
    leave_offset: 8.0,
    leave: Duration::from_millis(snip_geometry::design::motion::FAST_MS),
    leave_fade: MOVING_FADE,
};

/// The "copied" toast: a 12 DIP drop over 250 ms with an 83 ms fade
/// in; a fade out over 167 ms, as it does not move then. The toast's own motion, as it moves beside
/// a bar too ([`crate::toast_motion`]).
pub const TOAST_MOTION: Motion = Motion {
    enter_offset: -TOAST_ENTER_DIP,
    enter_move: TOAST_ENTER_MOVE,
    enter_fade: TOAST_ENTER_FADE,
    leave_offset: 0.0,
    leave: TOAST_LEAVE,
    leave_fade: TOAST_LEAVE,
};

/// Where a transient window is in its life.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    /// Coming in from `from_opacity` and `from_offset` (DIPs) since `start`.
    Entering {
        /// When it started.
        start: Instant,
        /// The opacity it started from, 0 to 1.
        from_opacity: f32,
        /// The offset it started from, DIPs.
        from_offset: f32,
    },
    /// At rest, fully shown.
    Shown,
    /// Going out from `from_opacity` and `from_offset` (DIPs) since `start`.
    Leaving {
        /// When it started.
        start: Instant,
        /// The opacity it started from, 0 to 1.
        from_opacity: f32,
        /// The offset it started from, DIPs.
        from_offset: f32,
    },
}

impl Phase {
    /// The start of an entrance from nothing at `now`.
    pub fn enter(motion: &Motion, now: Instant) -> Phase {
        Phase::Entering {
            start: now,
            from_opacity: 0.0,
            from_offset: motion.enter_offset,
        }
    }

    /// Whether frames are needed.
    pub fn moving(&self) -> bool {
        !matches!(self, Phase::Shown)
    }
}

/// One frame of a transient window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    /// 0 (invisible) to 1.
    pub opacity: f32,
    /// Vertical offset from the place at rest, in DIPs, positive downwards.
    pub offset: f32,
    /// The phase has ended: an entrance is at rest, a leave is gone.
    pub done: bool,
}

/// The fraction of `span` that has passed from `start` to `now`, 0 to 1; a zero span is
/// over at once.
fn progress(start: Instant, now: Instant, span: Duration) -> f32 {
    if span.is_zero() {
        return 1.0;
    }
    (now.saturating_duration_since(start).as_secs_f32() / span.as_secs_f32()).min(1.0)
}

/// The frame of `phase` at `now`. With `animate` false (Windows' "Animation effects" off)
/// there is no motion: an entrance is at rest at once and a leave is gone at once.
pub fn frame(motion: &Motion, phase: Phase, now: Instant, animate: bool) -> Frame {
    match phase {
        Phase::Shown => Frame {
            opacity: 1.0,
            offset: 0.0,
            done: false,
        },
        Phase::Entering { .. } if !animate => Frame {
            opacity: 1.0,
            offset: 0.0,
            done: true,
        },
        Phase::Leaving { .. } if !animate => Frame {
            opacity: 0.0,
            offset: motion.leave_offset,
            done: true,
        },
        Phase::Entering {
            start,
            from_opacity,
            from_offset,
        } => {
            let fade = progress(start, now, motion.enter_fade);
            let travel = progress(start, now, motion.enter_move);
            // Aimed [`LAND_DIP`] past its place, it stops there: in place sooner, on steps
            // no further apart than the ones before (as the bars land).
            let way = from_offset.abs();
            let left = ((way + LAND_DIP) * (1.0 - decelerate(travel)) - LAND_DIP).max(0.0);
            Frame {
                opacity: from_opacity + (1.0 - from_opacity) * fade,
                offset: left.copysign(from_offset),
                done: fade >= 1.0 && (travel >= 1.0 || left == 0.0),
            }
        }
        Phase::Leaving {
            start,
            from_opacity,
            from_offset,
        } => {
            let t = progress(start, now, motion.leave);
            let e = accelerate(t);
            let fade = progress(start, now, motion.leave_fade);
            Frame {
                opacity: from_opacity * (1.0 - fade),
                offset: from_offset + (motion.leave_offset - from_offset) * e,
                // Faded out, it is gone: what still moves can no longer be seen.
                done: t >= 1.0 || fade >= 1.0,
            }
        }
    }
}

/// What an animation frame sets on the window: its layered alpha and the top edge of the
/// window on the virtual desktop. Two frames with the same placement need no window call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    /// The layered alpha, 0 to 255.
    pub alpha: u8,
    /// The window's top edge, physical pixels on the virtual desktop.
    pub y: i32,
}

impl Placement {
    /// The placement of `frame` for a window whose top at rest is `rest_y`, at
    /// `scale_percent`.
    pub fn of(frame: &Frame, rest_y: i32, scale_percent: u32) -> Placement {
        Placement {
            alpha: alpha(frame.opacity),
            y: rest_y + dip_to_px(frame.offset, scale_percent),
        }
    }
}

/// The layered alpha of `opacity` (0 to 1).
pub fn alpha(opacity: f32) -> u8 {
    (opacity.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Shows the window `hwnd`, left edge at `x`, at `to` when it was at `from`: only what
/// changed is set, both one after the other, so the compositor takes them on the same
/// frame. Nothing is painted.
pub fn apply_placement(hwnd: HWND, x: i32, from: Placement, to: Placement) {
    if to.alpha != from.alpha {
        // SAFETY: our layered window; plain values.
        let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), to.alpha, LWA_ALPHA) };
    }
    if to.y != from.y {
        move_to(hwnd, x, to.y);
    }
}

/// The desktop compositor's frame clock, for the loop of the UI thread: [`FrameClock::handle`]
/// signals once at the compositor's next frame after each [`FrameClock::request`].
///
/// `DCompositionWaitForCompositorClock` (Windows 11) blocks, and its documentation expects
/// it on a thread of its own rather than on a UI thread; this one only waits for a
/// request, waits for the clock and sets an event. Requests made before the clock ticks
/// count once, so the UI thread gets at most one signal per compositor frame however often
/// it asks; none is made while nothing animates, and the thread then sleeps.
pub struct FrameClock {
    /// Auto-reset events, as raw values: `HANDLE` is not `Sync`. They live as long as the
    /// process.
    request: isize,
    tick: isize,
}

/// How long one wait for the compositor's clock may take; when it fails (the display is
/// off, for example) the thread waits [`CLOCK_FALLBACK`] instead.
const CLOCK_LIMIT_MS: u32 = 100;
// A frame interval, not motion: what to wait when the compositor clock is missing.
const CLOCK_FALLBACK: Duration = Duration::from_millis(16);

impl FrameClock {
    /// The process's clock, its thread started on first use; `None` if it could not be made
    /// (callers then fall back to the loop's own time limit).
    pub fn get() -> Option<&'static FrameClock> {
        static CLOCK: OnceLock<Option<FrameClock>> = OnceLock::new();
        CLOCK.get_or_init(FrameClock::start).as_ref()
    }

    fn start() -> Option<FrameClock> {
        // SAFETY: plain calls; unnamed auto-reset events, not signalled.
        let made = unsafe {
            CreateEventW(None, false, false, PCWSTR::null())
                .and_then(|r| CreateEventW(None, false, false, PCWSTR::null()).map(|t| (r, t)))
        };
        let (request, tick) = match made {
            Ok((r, t)) => (r.0 as isize, t.0 as isize),
            Err(e) => {
                warn!("transient: no frame clock: CreateEventW: {e}");
                return None;
            }
        };
        let spawned = std::thread::Builder::new()
            .name("snip-frame-clock".into())
            .spawn(move || clock_thread(request, tick));
        if let Err(e) = spawned {
            warn!("transient: no frame clock: {e}");
            return None;
        }
        Some(FrameClock { request, tick })
    }

    /// Asks for one signal of [`FrameClock::handle`] at the compositor's next frame.
    pub fn request(&self) {
        // SAFETY: an event of this clock, never closed.
        let _ = unsafe { SetEvent(HANDLE(self.request as *mut _)) };
    }

    /// The handle to wait on; waiting takes the signal.
    pub fn handle(&self) -> HANDLE {
        HANDLE(self.tick as *mut _)
    }
}

/// The clock's thread: one compositor tick per request, for the life of the process.
fn clock_thread(request: isize, tick: isize) {
    let (request, tick) = (HANDLE(request as *mut _), HANDLE(tick as *mut _));
    // Waking late would make the frame late; the thread does next to nothing.
    // SAFETY: the pseudo-handle of this thread.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    loop {
        // SAFETY: events made for this thread, never closed.
        if unsafe { WaitForSingleObject(request, INFINITE) } != WAIT_OBJECT_0 {
            std::thread::sleep(CLOCK_FALLBACK);
            continue;
        }
        // With no handles, 0 (WAIT_OBJECT_0 + 0, STATUS_SUCCESS) is the clock's tick.
        // SAFETY: no handles; a plain timeout.
        if unsafe { DCompositionWaitForCompositorClock(None, CLOCK_LIMIT_MS) } != 0 {
            std::thread::sleep(CLOCK_FALLBACK);
        }
        // SAFETY: as above.
        let _ = unsafe { SetEvent(tick) };
    }
}

/// Zero or one waitable handle returned by [`request_frame`] without heap allocation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameWaits(Option<HANDLE>);

impl FrameWaits {
    /// The handle slice (`0` or `1` element), for `MsgWaitForMultipleObjectsEx`.
    pub fn as_slice(&self) -> &[HANDLE] {
        self.0.as_slice()
    }

    /// Number of handles (`0` or `1`).
    pub fn len(&self) -> usize {
        usize::from(self.0.is_some())
    }

    /// True when no frame clock handle is available.
    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// The frame clock handle, if available.
    pub fn first(&self) -> Option<&HANDLE> {
        self.0.as_ref()
    }
}

impl IntoIterator for FrameWaits {
    type Item = HANDLE;
    type IntoIter = std::option::IntoIter<HANDLE>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// The handle a transient window that needs a frame gives the loop to wait on: the frame
/// clock's, after asking it for the next tick; empty without a clock (the loop then wakes
/// at its time limit).
pub fn request_frame() -> FrameWaits {
    FrameWaits(FrameClock::get().map(|c| {
        c.request();
        c.handle()
    }))
}

/// Whether a turn woken by `signalled` is a frame for the transient windows: the frame
/// clock's signal, or `None` (the loop's wait timed out, so the frame is due anyway).
pub fn is_frame(signalled: Option<HANDLE>) -> bool {
    match signalled {
        None => true,
        Some(h) => FrameClock::get().is_none_or(|c| c.handle() == h),
    }
}

/// The primary monitor's work area and scale in percent. Windows' own notifications
/// appear there.
pub fn primary_work_area() -> Result<(Rect, u32), WinError> {
    // SAFETY: plain values; MONITOR_DEFAULTTOPRIMARY always gives a monitor.
    let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    work_area_of(monitor)
}

/// The work area and scale in percent of the monitor that holds most of `area` (physical
/// pixels on the virtual desktop), or the nearest one.
pub fn work_area_for(area: Rect) -> Result<(Rect, u32), WinError> {
    let r = RECT {
        left: area.left,
        top: area.top,
        right: area.right,
        bottom: area.bottom,
    };
    // SAFETY: `r` is a live local; MONITOR_DEFAULTTONEAREST always gives a monitor.
    let monitor = unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) };
    work_area_of(monitor)
}

/// The work area and scale in percent of `monitor`.
fn work_area_of(monitor: HMONITOR) -> Result<(Rect, u32), WinError> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a live MONITORINFO with cbSize set.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let e = windows::core::Error::from_thread();
        return Err(WinError::new("transient: GetMonitorInfoW", e.code().0));
    }
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    // SAFETY: `monitor` came from MonitorFromPoint; both pointers are live locals.
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
        .map_err(|e| WinError::new("transient: GetDpiForMonitor", e.code().0))?;
    let r = info.rcWork;
    let work = Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    Ok((work, ((dpi_x * 100 + 48) / 96).clamp(100, 500)))
}

/// Makes a hidden transient window of the class `class` (registered here on first use,
/// with `wndproc`) at `rect`, named `name` for Narrator, at `opacity`. Its window
/// procedure should first pass every message to [`frame_message`].
pub fn create_window(
    class: PCWSTR,
    name: PCWSTR,
    wndproc: WNDPROC,
    rect: Rect,
    opacity: f32,
) -> Result<HWND, WinError> {
    // SAFETY: no module name: the handle of this program, which is never freed.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::new("transient: GetModuleHandleW", e.code().0))?;
    let instance = HINSTANCE::from(module);
    // SAFETY: a system cursor; no module.
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: wndproc,
        hInstance: instance,
        hCursor: cursor,
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: `wc` is complete and its strings are static.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let e = windows::core::Error::from_thread();
        if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(WinError::new("transient: RegisterClassExW", e.code().0));
        }
    }
    // SAFETY: the class is registered; the class name is static and the window name lives
    // through the call, which copies it. No create parameter: the caller attaches its
    // state after creation.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED,
            class,
            name,
            WS_POPUP | WS_CAPTION,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|e| WinError::new("transient: CreateWindowExW", e.code().0))?;
    // A layered window shows nothing until its opacity is set.
    set_opacity(hwnd, opacity);
    // Our own card or toast must not end up in the next capture while still on screen
    // (unless the demo switch keeps it capturable, `snip_win::demo_show_chrome`).
    // Best effort: before Windows 10 2004 the call fails and the window stays capturable.
    let _ = snip_win::leave_out_of_captures(hwnd);
    Ok(hwnd)
}

/// Where a [`Host`] waits, hidden, between two uses; shared by its owner and the window
/// that uses it, which puts it back when it closes.
pub type HostSlot = Rc<RefCell<Option<Host>>>;

/// A transient window made by [`create_window`] with Windows' material and a paced,
/// transparent swap chain, kept for reuse: hidden while it waits in its [`HostSlot`].
/// Dropping it destroys the window.
pub struct Host {
    hwnd: HWND,
    target: Option<Target>,
    /// The device the target was made on: after a graphics reset it is useless.
    device: usize,
    dark: bool,
    /// Windows' backdrop could be set (see [`apply_material`]).
    backdrop: bool,
    /// Owned by a capture's overlay window ([`Host::lend`]) until it hides.
    lent: Cell<bool>,
    /// The window's name, without its terminating zero: it is renamed only to another
    /// ([`Host::put`]; a rename is a window call).
    name: RefCell<Vec<u16>>,
}

/// The characters of `name`, without the terminating zero.
fn wide(name: PCWSTR) -> Vec<u16> {
    if name.is_null() {
        return Vec::new();
    }
    // SAFETY: the callers' names are zero-terminated strings that live through the call.
    unsafe { name.as_wide() }.to_vec()
}

thread_local! {
    /// This thread's windows lent to an overlay window ([`Host::lend`]).
    static LENT: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

/// Whether `hwnd` is a transient window lent to an overlay window ([`Host::lend`]): the
/// overlay lets go of it before it destroys that window, which would destroy it too.
pub fn is_lent(hwnd: HWND) -> bool {
    LENT.with(|l| l.borrow().contains(&(hwnd.0 as isize)))
}

/// Of a capture's overlay windows `owners` (each with its monitor's bounds), the one on the
/// monitor that holds `at`, or the first; `None` without any.
pub fn owner_for(owners: &[(isize, Rect)], at: Point) -> Option<HWND> {
    owners
        .iter()
        .find(|(_, bounds)| bounds.contains(at))
        .or(owners.first())
        .map(|&(h, _)| HWND(h as *mut core::ffi::c_void))
}

impl Host {
    /// Makes a hidden transient window of `class` at `rect`, named `name`, with its swap
    /// chain from `renderer`; the pointer goes through it when `click_through`.
    pub fn new(
        renderer: &Renderer,
        class: PCWSTR,
        name: PCWSTR,
        wndproc: WNDPROC,
        rect: Rect,
        click_through: bool,
    ) -> Result<Host, WinError> {
        let hwnd = create_window(class, name, wndproc, rect, 0.0)?;
        if click_through {
            self::click_through(hwnd);
        }
        let dark = snip_win::is_dark_mode();
        let backdrop = apply_material(hwnd, dark) != Surface::Solid;
        let target = match renderer.for_paced_window(hwnd.0 as isize, true) {
            Ok(t) => t,
            Err(e) => {
                // SAFETY: our window, made above on this thread, never shown.
                let _ = unsafe { DestroyWindow(hwnd) };
                return Err(e);
            }
        };
        Ok(Host {
            hwnd,
            target: Some(target),
            device: renderer.device().as_raw() as usize,
            dark,
            backdrop,
            lent: Cell::new(false),
            name: RefCell::new(wide(name)),
        })
    }

    /// Lends the window to `owner`, a capture's overlay window about to show over it: an
    /// owned window stays above its owner however that is raised or activated, so the
    /// window can leave there rather than vanish under the overlay, whose frozen picture
    /// leaves it out. Given back when it hides ([`Host::hide`]). One window call.
    pub fn lend(&self, owner: HWND) {
        // SAFETY: our window, on this thread; a popup's "parent" slot is its owner.
        unsafe { SetWindowLongPtrW(self.hwnd, GWLP_HWNDPARENT, owner.0 as isize) };
        if !self.lent.replace(true) {
            LENT.with(|l| l.borrow_mut().push(self.hwnd.0 as isize));
        }
    }

    /// Owned by no window again, if lent ([`Host::lend`]).
    fn give_back(&self) {
        if self.lent.replace(false) {
            // SAFETY: as in `lend`.
            unsafe { SetWindowLongPtrW(self.hwnd, GWLP_HWNDPARENT, 0) };
            let raw = self.hwnd.0 as isize;
            LENT.with(|l| l.borrow_mut().retain(|&h| h != raw));
        }
    }

    /// Takes the host waiting in `slot` if it still works with `renderer`, else makes one
    /// with [`Host::new`] (a graphics reset leaves the old one useless; it is destroyed).
    pub fn take_or_new(
        slot: &HostSlot,
        renderer: &Renderer,
        make: impl FnOnce(&Renderer) -> Result<Host, WinError>,
    ) -> Result<Host, WinError> {
        let waiting = slot.borrow_mut().take();
        match waiting {
            Some(h) if h.target.is_some() && h.device == renderer.device().as_raw() as usize => {
                Ok(h)
            }
            _ => make(renderer),
        }
    }

    /// The window.
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Its swap chain, until [`Host::release_target`].
    pub fn target_mut(&mut self) -> Option<&mut Target> {
        self.target.as_mut()
    }

    /// Gets the hidden window ready to show at `rect` and `opacity`, named `name`, in the
    /// theme `dark`, with its swap chain at its size. The surface its content paints.
    pub fn place(
        &mut self,
        rect: Rect,
        opacity: f32,
        name: PCWSTR,
        dark: bool,
    ) -> Result<Surface, WinError> {
        let surface = self.fit(rect, dark)?;
        self.put(rect, Some(opacity), name, false);
        Ok(surface)
    }

    /// Names the window `name` (unless it is hidden and has that name), sets its `opacity` (unless
    /// `None`: as it is) and puts it at `rect`, at the top of the topmost windows; shows it
    /// too when `show` (without activating it), in the same window call. The window calls
    /// of [`Host::place`]: they hold the window manager's lock, which other threads' window
    /// and clipboard calls wait for.
    pub fn put(&self, rect: Rect, opacity: Option<f32>, name: PCWSTR, show: bool) {
        let hwnd = self.hwnd;
        let wanted = wide(name);
        // A shown window is renamed even to the same name, so a screen reader hears it
        // again (a toast taking the place of one saying the same).
        // SAFETY: plain query of our own window.
        let shown = unsafe { IsWindowVisible(hwnd) }.as_bool();
        if shown || *self.name.borrow() != wanted {
            // SAFETY: our window, on this thread; the name lives through the call, which
            // copies it.
            let _ = unsafe { SetWindowTextW(hwnd, name) };
            *self.name.borrow_mut() = wanted;
        }
        if let Some(opacity) = opacity {
            set_opacity(hwnd, opacity);
        }
        let flags = if show {
            SWP_NOACTIVATE | SWP_SHOWWINDOW
        } else {
            SWP_NOACTIVATE
        };
        // SAFETY: our window; plain values. Without SWP_SHOWWINDOW it stays hidden. To the
        // top of the topmost windows, as a window made now would be.
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                flags,
            )
        };
    }

    /// The part of [`Host::place`] without window calls (unless the theme changed): the
    /// swap chain at least the size of `rect`, Windows' material in the theme `dark`. The
    /// surface its content paints.
    pub fn fit(&mut self, rect: Rect, dark: bool) -> Result<Surface, WinError> {
        if dark != self.dark {
            self.dark = dark;
            self.backdrop = apply_material(self.hwnd, dark) != Surface::Solid;
        }
        let wanted = Size {
            w: u32::try_from(rect.right - rect.left).unwrap_or(1),
            h: u32::try_from(rect.bottom - rect.top).unwrap_or(1),
        };
        match self.target.as_mut() {
            // Resizing the buffers takes a while; one too large costs nothing (the content
            // paints from the top-left and clears the rest, which is outside the window).
            Some(t) => t.resize(buffer_size(t.size(), wanted))?,
            None => return Err(WinError::new("transient: no swap chain", E_FAIL.0)),
        }
        Ok(if !self.backdrop {
            Surface::Solid
        } else if snip_win::transparency_effects_enabled() {
            Surface::System
        } else {
            Surface::SystemFlat
        })
    }

    /// Lets the swap chain go while the window still exists, when it is being destroyed;
    /// the host is then of no further use.
    pub fn release_target(&mut self) {
        self.target = None;
    }

    /// Hides the window, for its next use; one lent to an overlay window is given back.
    pub fn hide(&self) {
        on_top::hidden(self.hwnd);
        // SAFETY: our window, on this thread.
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        set_opacity(self.hwnd, 0.0);
        self.give_back();
    }

    /// Puts the hidden host back in `slot` for the next use; a host whose swap chain failed
    /// (`broken`) is destroyed instead, so the next use makes a new one.
    pub fn put_back(self, slot: &HostSlot, broken: bool) {
        self.hide();
        if !broken && let Ok(mut s) = slot.try_borrow_mut() {
            *s = Some(self);
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        on_top::hidden(self.hwnd);
        self.give_back();
        // The swap chain first, while the window still exists.
        self.target = None;
        // SAFETY: our window, on the thread that made it (a `Host` is neither Send nor
        // Sync).
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Lets the pointer go through `hwnd` (made by [`create_window`], so layered) to whatever
/// is under it, in any program: Windows skips a layered window with `WS_EX_TRANSPARENT`
/// when it looks for the window under the pointer.
pub fn click_through(hwnd: HWND) {
    set_click_through(hwnd, true);
}

/// Lets the pointer go through `hwnd` (`on`, as [`click_through`]) or makes it take the
/// pointer again.
pub fn set_click_through(hwnd: HWND, on: bool) {
    // SAFETY: our window, on this thread; only its extended style changes.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let style = if on {
            style | WS_EX_TRANSPARENT.0 as isize
        } else {
            style & !(WS_EX_TRANSPARENT.0 as isize)
        };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
    }
}

/// Puts Windows' material behind `hwnd` (made by [`create_window`], not shown yet) in the
/// theme `dark`, with rounded corners and no DWM transitions. [`Surface::System`] when the
/// backdrop is on; [`Surface::SystemFlat`] when it is but "Transparency effects" is off, so
/// DWM draws its solid colour; [`Surface::Solid`] when this Windows has none, and the
/// content must paint its own surface.
pub fn apply_material(hwnd: HWND, dark: bool) -> Surface {
    /// Sets one DWM attribute of `hwnd` to `value`.
    fn set<T>(
        hwnd: HWND,
        attribute: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE,
        value: T,
    ) -> bool {
        // SAFETY: `value` is a live local of the size passed, as each attribute expects
        // (BOOL, DWM_WINDOW_CORNER_PREFERENCE or DWM_SYSTEMBACKDROP_TYPE, all 4 bytes).
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute,
                (&raw const value).cast(),
                size_of::<T>() as u32,
            )
        }
        .is_ok()
    }
    // The material, border and shadow follow the theme; DWM's own animations would fight
    // ours. Neither matters enough to give up the window when refused.
    set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL::from(dark));
    set(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, BOOL::from(true));
    set(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    // SAFETY: our window; `margins` is a live local.
    let extended = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) }.is_ok();
    // Refused before Windows 11 22H2, which does not know the attribute.
    let backdrop = extended && set(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW);
    // SAFETY: our window; only the frame is recalculated, so the attributes take effect.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    if backdrop {
        if snip_win::transparency_effects_enabled() {
            Surface::System
        } else {
            Surface::SystemFlat
        }
    } else {
        Surface::Solid
    }
}

/// Shows `hwnd` without activating it, its frame drawn as active so DWM draws the
/// material rather than its inactive flat colour. Until it is hidden, it goes back above
/// a topmost window that takes the foreground ([`on_top`]).
pub fn show(hwnd: HWND) {
    // SAFETY: our window, on this thread. SW_SHOWNOACTIVATE leaves the focus alone.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    shown(hwnd);
}

/// What [`show`] does once the window shows (shown by [`Host::put`]): its frame drawn as
/// active, kept on top until hidden.
pub fn shown(hwnd: HWND) {
    // SAFETY: our window, on this thread; the message goes to our own window procedure,
    // through `frame_message`.
    unsafe { SendMessageW(hwnd, WM_NCACTIVATE, Some(WPARAM(1)), Some(LPARAM(0))) };
    on_top::shown(hwnd);
}

/// Shows `hwnd` as [`show`] does, but directly under `above` (our own window, shown and
/// topmost) rather than at the top: in one window call, so it never shows above it. It
/// stays topmost, and stays under `above` when the shown windows go back on top
/// ([`on_top::shown_under`]).
pub fn show_under(hwnd: HWND, above: HWND) {
    // SAFETY: our windows, on this thread; plain values. The message goes to our own
    // window procedure, through `frame_message`.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(above),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
        );
        SendMessageW(hwnd, WM_NCACTIVATE, Some(WPARAM(1)), Some(LPARAM(0)));
    }
    on_top::shown_under(hwnd, above);
}

/// Sets the opacity of the whole window, material, border and shadow included: 0 to 1.
pub fn set_opacity(hwnd: HWND, opacity: f32) {
    // SAFETY: our layered window; plain values.
    let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha(opacity), LWA_ALPHA) };
}

/// The size a host's buffers take for a window of `wanted`, when they are `current`: they
/// only grow, so the toast's two texts and the card's two heights share one set.
pub fn buffer_size(current: Size, wanted: Size) -> Size {
    Size {
        w: current.w.max(wanted.w),
        h: current.h.max(wanted.h),
    }
}

/// Moves `hwnd` so its top-left corner is at `x`, `y`, keeping its size, Z order and
/// activation. Nothing repaints (the content is DirectComposition's and moves with the
/// window), and no WM_WINDOWPOSCHANGING is sent: the move is a single, cheap window call.
/// No SWP_NOCOPYBITS: there are no window bits to copy, and it would invalidate the window.
pub fn move_to(hwnd: HWND, x: i32, y: i32) {
    // SAFETY: our window; plain values.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE
                | SWP_NOZORDER
                | SWP_NOOWNERZORDER
                | SWP_NOACTIVATE
                | SWP_NOREDRAW
                | SWP_NOSENDCHANGING,
        )
    };
}

/// The handling every transient window needs, before its own: no frame inside the
/// window, all of it client area, never activated by a click, the frame always drawn as
/// active. `None` for the other messages.
pub fn frame_message(hwnd: HWND, msg: u32) -> Option<LRESULT> {
    match msg {
        // The client area is the whole window: no caption or border inside it.
        WM_NCCALCSIZE => Some(LRESULT(0)),
        WM_NCHITTEST => Some(LRESULT(HTCLIENT as isize)),
        // A click must not take the focus from the window the user is working in.
        WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
        // Always active, so DWM keeps drawing the material; -1: no frame to repaint.
        WM_NCACTIVATE => {
            // SAFETY: the default handling of our own window's message, with TRUE.
            Some(unsafe { DefWindowProcW(hwnd, WM_NCACTIVATE, WPARAM(1), LPARAM(-1)) })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: Motion = CARD_MOTION;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// The toast and the card land like the bars: the whole-pixel steps of their entrance,
    /// at 60 and 240 Hz and at 100, 150 and 200 %, go one way and come at most three
    /// refreshes apart (12.5 ms at 240 Hz: at 100 % its 12 pixels take 15 frames) until the
    /// window is in place, early, so no lone last pixel ticks in long after the one before
    /// (it came 10 to 12 refreshes after the one before it on the curve's tail).
    #[test]
    fn toast_and_card_entrances_land_without_a_late_tick() {
        for motion in [CARD_MOTION, TOAST_MOTION] {
            for hz in [60_u32, 240] {
                for scale in [100_u32, 150, 200] {
                    let t0 = Instant::now();
                    let phase = Phase::enter(&motion, t0);
                    let refresh = Duration::from_secs_f64(1.0 / f64::from(hz));
                    let ys: Vec<i32> = (0..=hz / 2)
                        .map(|n| {
                            Placement::of(&frame(&motion, phase, t0 + refresh * n, true), 0, scale)
                                .y
                        })
                        .collect();
                    let what = format!("{motion:?} at {hz} Hz, {scale} %: {ys:?}");
                    assert!(
                        ys.windows(2)
                            .all(|w| (w[1] - w[0]).signum() != motion.enter_offset.signum() as i32),
                        "one way: {what}"
                    );
                    let landed = ys.iter().position(|&y| y == 0).unwrap_or(ys.len());
                    assert!(
                        refresh * landed as u32 <= Duration::from_millis(75),
                        "in place early: {what}"
                    );
                    let steps: Vec<usize> = (1..=landed).filter(|&n| ys[n] != ys[n - 1]).collect();
                    assert!(
                        steps.windows(2).all(|w| w[1] - w[0] <= 3),
                        "steps at most three refreshes apart: {what}"
                    );
                }
            }
        }
    }

    #[test]
    fn entrance_fades_in_then_settles_once_the_rise_is_over() {
        let t0 = Instant::now();
        let phase = Phase::enter(&M, t0);
        let at = |d: Duration| frame(&M, phase, t0 + d, true);
        assert_eq!(
            at(Duration::ZERO),
            Frame {
                opacity: 0.0,
                offset: M.enter_offset,
                done: false,
            }
        );
        // The fade is linear: half way at half its time.
        assert!((at(M.enter_fade / 2).opacity - 0.5).abs() < 1e-3);
        assert_eq!(at(M.enter_fade).opacity, 1.0);
        // Decelerate: most of the way after a third of the time.
        assert!(at(M.enter_move / 3).offset < M.enter_offset * 0.25);
        // Aimed past its place, it is there well before the curve's end, and done once the
        // fade is over too.
        let landed = at(ms(70));
        assert!(landed.offset == 0.0 && !landed.done, "{landed:?}");
        assert_eq!(
            at(M.enter_fade),
            Frame {
                opacity: 1.0,
                offset: 0.0,
                done: true
            }
        );
        assert!(at(ms(5000)).done);
    }

    #[test]
    fn leave_fades_and_drops_to_its_offset() {
        let t0 = Instant::now();
        let phase = Phase::Leaving {
            start: t0,
            from_opacity: 1.0,
            from_offset: 0.0,
        };
        let at = |d: Duration| frame(&M, phase, t0 + d, true);
        assert_eq!(at(Duration::ZERO).opacity, 1.0);
        assert_eq!(at(Duration::ZERO).offset, 0.0);
        // The fade even over 83 ms, the drop on accelerate over 167: slow at first.
        let half = at(M.leave_fade / 2);
        assert!((half.opacity - 0.5).abs() < 0.01 && half.offset < M.leave_offset * 0.2);
        let end = at(M.leave);
        assert_eq!(
            (end.opacity, end.offset, end.done),
            (0.0, M.leave_offset, true)
        );
    }

    /// The card drops as it leaves, so it fades over 83 ms and is gone then; the toast
    /// leaves without moving, so it keeps 167 ms. Frame by frame at 60 and 240 Hz.
    #[test]
    fn the_card_fades_out_as_it_drops_and_the_toast_where_it_is() {
        let t0 = Instant::now();
        let phase = Phase::Leaving {
            start: t0,
            from_opacity: 1.0,
            from_offset: 0.0,
        };
        for (motion, span) in [(CARD_MOTION, 0.083_f32), (TOAST_MOTION, 0.167)] {
            for hz in [60_u32, 240] {
                let mut last = -1.0_f32;
                for n in 0..=hz / 5 {
                    let t = n as f32 / hz as f32;
                    let f = frame(&motion, phase, t0 + Duration::from_secs_f32(t), true);
                    let want = (1.0 - t / span).max(0.0);
                    assert!((f.opacity - want).abs() < 1e-3, "{hz} Hz {n}: {f:?}");
                    assert_eq!(f.done, t >= span, "{hz} Hz {n}: {f:?}");
                    assert!(f.offset >= last && f.offset <= motion.leave_offset, "{f:?}");
                    last = f.offset;
                }
            }
        }
    }

    #[test]
    fn a_return_while_leaving_starts_where_it_was() {
        let t0 = Instant::now();
        let phase = Phase::Entering {
            start: t0,
            from_opacity: 0.6,
            from_offset: 3.0,
        };
        let f = frame(&CARD_MOTION, phase, t0, true);
        assert!((f.opacity - 0.6).abs() < 1e-6 && (f.offset - 3.0).abs() < 1e-6);
        assert!(frame(&M, phase, t0 + M.enter_move.max(M.enter_fade), true).done);
    }

    #[test]
    fn no_motion_with_animation_effects_off() {
        let t0 = Instant::now();
        let enter = frame(&CARD_MOTION, Phase::enter(&CARD_MOTION, t0), t0, false);
        assert_eq!(
            enter,
            Frame {
                opacity: 1.0,
                offset: 0.0,
                done: true
            }
        );
        let leave = Phase::Leaving {
            start: t0,
            from_opacity: 1.0,
            from_offset: 0.0,
        };
        let f = frame(&CARD_MOTION, leave, t0, false);
        assert!(f.done && f.opacity == 0.0);
    }

    /// The placements of an entrance at `hz`, one per display frame, from its first frame
    /// until it is at rest.
    fn entrance_placements(motion: &Motion, hz: u32, rest_y: i32, scale: u32) -> Vec<Placement> {
        let t0 = Instant::now();
        let phase = Phase::enter(motion, t0);
        let mut out = Vec::new();
        for i in 0.. {
            let f = frame(motion, phase, t0 + Duration::from_secs(i) / hz, true);
            out.push(Placement::of(&f, rest_y, scale));
            if f.done {
                break;
            }
        }
        out
    }

    #[test]
    fn placement_is_the_frame_in_window_terms() {
        let f = Frame {
            opacity: 0.5,
            offset: 16.0,
            done: false,
        };
        assert_eq!(
            Placement::of(&f, 1000, 150),
            Placement {
                alpha: 128,
                y: 1024
            }
        );
        let rest = Frame {
            opacity: 1.0,
            offset: 0.0,
            done: true,
        };
        assert_eq!(
            Placement::of(&rest, 1000, 150),
            Placement {
                alpha: 255,
                y: 1000
            }
        );
        assert_eq!(alpha(-1.0), 0);
        assert_eq!(alpha(2.0), 255);
    }

    #[test]
    fn card_entrance_rises_and_fades_in_steadily_to_rest() {
        // 240 Hz at 150 %: one placement per display frame, no repaint involved.
        let p = entrance_placements(&CARD_MOTION, 240, 1000, 150);
        // In place early, at rest once the fade's 83 ms are over: 20 frames and the one at
        // rest, from 12 DIPs (18 pixels) down.
        assert_eq!(p.len(), 21);
        assert_eq!(p[0], Placement { alpha: 0, y: 1018 });
        assert_eq!(
            *p.last().unwrap_or(&p[0]),
            Placement {
                alpha: 255,
                y: 1000
            }
        );
        for w in p.windows(2) {
            // Never back: it only rises and only grows more opaque.
            assert!(w[1].y <= w[0].y && w[1].alpha >= w[0].alpha, "{w:?}");
        }
        // The fade (83 ms) changes the alpha on every one of its 20 frames.
        assert!(p[..20].windows(2).all(|w| w[1].alpha > w[0].alpha));
    }

    #[test]
    fn toast_entrance_drops_in_to_rest() {
        let p = entrance_placements(&TOAST_MOTION, 60, 40, 100);
        // The fade's 83 ms at 60 Hz: 5 frames and the one at rest.
        assert_eq!(p.len(), 6);
        assert_eq!(p[0], Placement { alpha: 0, y: 28 });
        assert_eq!(*p.last().unwrap_or(&p[0]), Placement { alpha: 255, y: 40 });
        assert!(p.windows(2).all(|w| w[1].y >= w[0].y));
    }

    #[test]
    fn buffers_only_grow() {
        let s = |w, h| Size { w, h };
        assert_eq!(buffer_size(s(300, 60), s(280, 60)), s(300, 60));
        assert_eq!(buffer_size(s(300, 60), s(320, 40)), s(320, 60));
        assert_eq!(buffer_size(s(1, 1), s(540, 504)), s(540, 504));
    }

    #[test]
    fn shown_is_at_rest_and_needs_no_frames() {
        let f = frame(&CARD_MOTION, Phase::Shown, Instant::now(), true);
        assert_eq!(
            f,
            Frame {
                opacity: 1.0,
                offset: 0.0,
                done: false
            }
        );
        assert!(!Phase::Shown.moving());
    }
}
