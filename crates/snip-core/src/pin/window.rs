//! One pin's window and its input: drag moves it, Ctrl+wheel (so a touchpad pinch, which
//! comes as that) zooms around the pointer and the wheel alone does nothing, Shift+wheel and the thumb wheel change its opacity, a
//! middle click resets both, the arrow keys nudge it, a double-click or Esc closes it. It
//! can let the mouse through ([`click_through`]), all but its badge: a click there takes the
//! mouse back ([`sync_badge`]).
//!
//! A borderless, topmost tool window (no taskbar button, not in Alt+Tab) whose only content
//! is the picture's DirectComposition visual ([`PinLayer`]). It is captured like any window.
//! What the user does to it that the window cannot settle by itself (a close, a right-click,
//! the pointer entering) goes into the manager's queue as a [`Note`].
//!
//! Its chrome (the shadow, the accent ring and the pin badge always, the close button on
//! hover, the zoom label, the hint) is a second window, owned by the pin's, left out of captures and click-through, made with the
//! pin's window so a pin taken from the spare shows with its frame ([`ChromeWindow`]). The
//! close button's clicks land in the pin's own window, which knows where the button is.

use snip_geometry::design::motion;
use snip_geometry::{
    Layout, Monitor, PIN_GRAB_DIP, Point, Rect, Size, dip_to_px, pin_clamp_drag,
    pin_keep_on_screen, pin_max_zoom, pin_min_zoom, pin_opacity_wheel, pin_windows,
    pin_zoom_around, pin_zoom_step, pin_zoom_wheel,
};
use snip_render::{
    ChromeLook, PinChrome, PinLayer, Renderer, pin_badge, pin_close_button, text_on_accent,
};
use snip_win::WinError;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;
use tracing::warn;
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT,
    TrackMouseEvent, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DeferWindowPos,
    DestroyWindow, EndDeferWindowPos, GW_HWNDNEXT, GW_HWNDPREV, GW_OWNER, GWL_EXSTYLE,
    GWLP_USERDATA, GetClassNameW, GetCursorPos, GetWindow, GetWindowLongPtrW, GetWindowRect,
    HTCLIENT, HTTRANSPARENT, HWND_TOP, HWND_TOPMOST, IDC_ARROW, IDC_SIZEALL, IsWindowVisible,
    KillTimer, LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, RegisterClassExW, SC_CLOSE,
    SET_WINDOW_POS_FLAGS, SW_HIDE, SW_SHOWNA, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW,
    SetCursor, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WM_APP, WM_CAPTURECHANGED, WM_CLOSE, WM_CONTEXTMENU, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_DWMCOLORIZATIONCOLORCHANGED, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_SETFOCUS, WM_SETTINGCHANGE,
    WM_SYSCOMMAND, WM_THEMECHANGED, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    WindowFromPoint,
};
use windows::core::{PCWSTR, w};

use super::{PinEvent, PinId};
use crate::compositor_stats;
use crate::frame_trace::{PinTrace, PinTraceKind, PinTraceRow};
use crate::vblank_guard;

/// The window class.
const CLASS: PCWSTR = w!("snip.pin");
/// The chrome window's class.
const CHROME_CLASS: PCWSTR = w!("snip.pinchrome");
/// The window's name, read by Narrator.
const NAME: PCWSTR = w!("Pinned screenshot");
/// Timer id: the close's fade has played; the window can go.
const TIMER_CLOSED: usize = 1;
/// Timer id: the pointer has rested on the pin: its hint may show.
const TIMER_HINT: usize = 2;
/// Timer id: the pointer has rested on a click-through pin's badge: its tooltip may show.
const TIMER_TIP: usize = 4;
/// Timer id: a hidden pin's fade has played; its windows can go out of sight.
const TIMER_HIDDEN: usize = 5;
/// Timer id: the chrome's fade back in after a capture's overlay has played; the chrome can
/// let go of it ([`PinChrome::settle_cover`]).
const TIMER_COVER: usize = 6;
/// Timer id: after a give-back with the pin still hovered, its hover is checked against the
/// window really under the pointer until it settles ([`settle_hover`]).
pub(super) const TIMER_SETTLE: usize = 7;
/// How often that check looks, and at most how many times: it stops as soon as the hover is
/// settled, and at the latest after these, so the pin never wakes for nothing.
const SETTLE_MS: u32 = 50;
const SETTLE_TICKS: u8 = 8;
/// Timer id: a new pin has landed; its hover is looked at once ([`landed`]).
pub(super) const TIMER_LANDED: usize = 8;
/// How long after a new pin shows that look comes: its landing has played (the ring and
/// shadow over 250 ms, the badge 83 ms later) and the overlay of the capture it was made
/// from, which fades out over it for 350 ms, has gone.
const LANDED_MS: u32 = 500;
/// Timer id: drops the compositor clock boost once a zoom burst or animation settles.
const TIMER_BOOST: usize = 9;
/// How long a zoom step or DirectComposition animation holds a compositor clock boost before
/// dropping cleanly (`200 ms` covers `motion::FAST_MS` = 167 ms with 2 frames margin; events
/// arriving while already boosted extend by one tick via [`PinState::boost_extended`] without
/// calling `SetTimer` on every zoom step).
const BOOST_MS: u32 = 200;
/// Consecutive zoom steps skipped before re-sampling compositor refresh statistics once fixed
/// nominal refresh has been confirmed on this pin.
const FIXED_ZOOM_RECHECK_STEPS: u16 = 64;
/// Refresh-period stretch factor above nominal refresh that confirms VRR / DRR before acquiring
/// a timed pin motion boost (matches `vrr_pacer::VRR_PERIOD_FACTOR`).
const PIN_VRR_PERIOD_FACTOR: f64 = 1.15;
/// Every timer a pin window sets.
const TIMERS: [usize; 8] = [
    TIMER_CLOSED,
    TIMER_HINT,
    TIMER_TIP,
    TIMER_HIDDEN,
    TIMER_COVER,
    TIMER_SETTLE,
    TIMER_LANDED,
    TIMER_BOOST,
];
/// The window class of a click-through pin's badge ([`sync_badge`]).
const BADGE_CLASS: PCWSTR = w!("snip.pinbadge");
/// The badge's window hands its mouse message (`wParam`, with its `lParam`) to the pin's.
const WM_BADGE: u32 = WM_APP + 0x50;
/// How long the pointer rests before the hint shows (board: 350 ms).
const HINT_REST_MS: u32 = 350;
/// How far the pointer moves with the button down before the pin is picked up, in DIPs.
const DRAG_SLOP_DIP: f32 = 3.0;
/// `MK_SHIFT` and `MK_CONTROL` in a wheel message's key state.
const MK_SHIFT: usize = 0x0004;
const MK_CONTROL: usize = 0x0008;
/// How far an arrow key nudges a focused pin, in pixels; with Shift, the larger.
const NUDGE_PX: (i32, i32) = (1, 10);

/// What a pin's window tells its manager.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Note {
    /// For the manager's owner, as it is.
    Event(PinEvent),
    /// The close (and its fade) is over: the window can go or wait for reuse.
    Gone(PinId),
    /// Showing a change failed (the graphics device may be lost): the manager's owner
    /// checks the device and, if it was, every pin is made again.
    Failed,
}

/// The queue the windows write into and the manager reads.
pub(super) type Notes = Rc<RefCell<VecDeque<Note>>>;

#[cfg(test)]
type BoostTargetSampler =
    Box<dyn FnMut(Option<snip_win::DisplayTargetKey>) -> Option<compositor_stats::DetailedCounts>>;

/// The state of one pin window, shared by its [`PinWindow`] and its window procedure.
pub(super) struct PinState {
    pub(super) id: Cell<PinId>,
    pub(super) layer: PinLayer,
    /// The picture's size in pixels.
    pub(super) picture: Cell<Size>,
    pub(super) zoom: Cell<f32>,
    /// Where its view is and how it shows: its windows and the picture's place in them
    /// ([`Placed`]).
    pub(super) placed: Cell<Placed>,
    /// The monitors as last read (as it was made, at a press, a display change), so a zoom
    /// step or a drag move finds the pointer's without asking Windows.
    pub(super) screens: RefCell<Option<Layout>>,
    /// What paints the zoom label in the zoom's own commit, shared by all pins; none until
    /// the manager has been handed one ([`super::PinManager::show_label`]).
    pub(super) painter: Rc<RefCell<Option<Rc<Renderer>>>>,
    /// The zoom showed its label in its own commit: the manager's showing of the same text
    /// for the same news is skipped ([`super::PinManager::show_label`]).
    pub(super) label_shown: Cell<bool>,
    /// In percent.
    pub(super) opacity: Cell<u8>,
    /// While the main button drags it.
    grab: Cell<Option<Drag>>,
    /// The compositor's clock boosted while it is dragged ([`snip_render::ClockBoost`]).
    drag_boost: Cell<Option<snip_render::ClockBoost>>,
    /// The compositor's clock boosted while it zooms or plays a DirectComposition animation
    /// (hover, opacity fade, close/hide/show), released by [`TIMER_BOOST`] or hide/park/close.
    motion_boost: Cell<Option<snip_render::ClockBoost>>,
    /// Set when another zoom step or animation occurs while `motion_boost` is already active so
    /// [`TIMER_BOOST`] extends by one periodic tick without resetting `SetTimer` on every step.
    boost_extended: Cell<bool>,
    /// Gates `motion_boost` to displays actually running below nominal refresh (VRR / DRR) so
    /// fixed-rate desktops incur zero boost acquisitions or timer work.
    boost_gate: Cell<PinBoostGate>,
    hovered: Cell<bool>,
    /// A `WM_MOUSELEAVE` is asked for ([`track_leave`]) and has not come yet. Forgotten at a
    /// give-back, as whatever Windows tracked went with the overlay: the next move over the
    /// pin asks again, from the window that really has the pointer.
    tracked: Cell<bool>,
    /// Looks left for the hover's check after a give-back ([`TIMER_SETTLE`]); 0 when it
    /// does not run.
    pub(super) settle_ticks: Cell<u8>,
    /// Wheel units gathered at 100 % (the zoom's detent, [`pin_zoom_wheel`]).
    zoom_held: Cell<i32>,
    /// Wheel units short of an opacity percent, kept for the next ([`pin_opacity_wheel`]).
    opacity_rest: Cell<i32>,
    /// It lets the mouse through to the windows under it ([`click_through`]).
    pub(super) through: Cell<bool>,
    /// A window of the pin's chrome that moves and sizes with it, in the same window call,
    /// `margin` pixels larger each side.
    pub(super) follower: Cell<Option<(HWND, i32)>>,
    /// It is closing (or closed): it takes no more input.
    pub(super) closing: Cell<bool>,
    /// It is hidden with the others ([`hide`]): out of sight and taking no input until shown
    /// again ([`show`]).
    pub(super) hidden: Cell<bool>,
    /// A capture's overlay is over it: its chrome's window is the overlay's ([`cover`]).
    /// Kept when the window is reused meanwhile, so [`uncover`] still gives it back.
    pub(super) covered: Cell<bool>,
    /// Windows' animation effects were on when it was made.
    pub(super) animate: Cell<bool>,
    /// It has the keyboard focus: its ring's glow shows.
    focused: Cell<bool>,
    /// How many more times a hint may show, for all pins ([`super::PinManager::show_hint`]).
    pub(super) hints_left: Rc<Cell<u8>>,
    /// Its hint shows.
    pub(super) hint_up: Cell<bool>,
    /// Where the pointer was last seen in the window.
    pub(super) pointer: Cell<Point>,
    /// The pointer is over the close button, and the main button went down on it.
    button_hot: Cell<bool>,
    button_down: Cell<bool>,
    /// While it lets the mouse through: the pointer is over its badge, and the main button
    /// went down on it.
    badge_hot: Cell<bool>,
    badge_down: Cell<bool>,
    /// The chrome, made with the window (none only when it could not be made).
    pub(super) chrome: RefCell<Option<ChromeWindow>>,
    /// Its [`PinWindow`] is being dropped: the window goes on purpose.
    dropping: Cell<bool>,
    /// The window is destroyed (WM_NCDESTROY came): it can never be shown or reused.
    pub(super) destroyed: Cell<bool>,
    /// Opt-in per-pin presentation and move trace (`SNIP_PIN_FRAME_TRACE`), `None` when off.
    pub(super) trace: RefCell<Option<PinTrace>>,
    /// Mirrors `trace.borrow().is_some()` so high-frequency `WM_MOUSEMOVE` skips `RefCell::borrow()`.
    trace_active: Cell<bool>,
    #[cfg(test)]
    boost_timer_arms: Cell<u32>,
    #[cfg(test)]
    boost_samples: RefCell<std::collections::VecDeque<Option<compositor_stats::DetailedCounts>>>,
    #[cfg(test)]
    boost_target_sampler: RefCell<Option<BoostTargetSampler>>,
    #[cfg(test)]
    boost_sample_queries: Cell<u32>,
    #[cfg(test)]
    boost_hz_queries: Cell<u32>,
    #[cfg(test)]
    test_screen_hz: RefCell<Vec<(Rect, f64)>>,
    notes: Notes,
}

/// Lightweight fixed-vs-VRR/DRR gate for a pin's timed [`PinState::motion_boost`].
///
/// Compares the actual display refresh interval from `DCompositionGetTargetStatistics` against
/// the monitor's nominal refresh period (`EnumDisplaySettingsW`). On a fixed-rate desktop,
/// returns `false` so zoom bursts and hover/close/opacity animations neither call
/// `DCompositionBoostCompositorClock` nor arm `TIMER_BOOST`.
#[derive(Debug, Clone, Copy, Default)]
struct PinBoostGate {
    monitor: isize,
    nominal_checked: bool,
    nominal_period: Option<std::time::Duration>,
    target_key: Option<snip_win::DisplayTargetKey>,
    comp_snap: Option<compositor_stats::DetailedCounts>,
    last_stretched: bool,
    fixed_zoom_skips: u16,
    #[cfg(test)]
    test_period_locked: bool,
}

impl PinBoostGate {
    fn target_key(&self) -> Option<snip_win::DisplayTargetKey> {
        self.target_key
    }

    fn has_baseline(&self) -> bool {
        self.comp_snap.is_some()
    }

    fn check_monitor_changed_with(&mut self, monitor_lookup: impl FnOnce() -> isize) -> bool {
        #[cfg(test)]
        if self.test_period_locked {
            return false;
        }
        if !self.nominal_checked {
            return false;
        }
        let mon = monitor_lookup();
        if mon != self.monitor {
            self.invalidate_display();
            return true;
        }
        false
    }

    fn ensure_nominal_with(
        &mut self,
        monitor_lookup: impl FnOnce() -> isize,
        display_lookup: impl FnOnce(isize) -> (Option<f64>, Option<snip_win::DisplayTargetKey>),
    ) {
        #[cfg(test)]
        if self.test_period_locked {
            return;
        }
        let mon = monitor_lookup();
        if self.nominal_checked {
            if mon == self.monitor {
                return;
            }
            self.invalidate_display();
        }
        self.nominal_checked = true;
        self.monitor = mon;
        let (hz, target_key) = display_lookup(mon);
        self.nominal_period = hz
            .filter(|&hz| hz > 0.0)
            .map(|hz| std::time::Duration::from_secs_f64(1.0 / hz));
        self.target_key = target_key;
    }

    fn invalidate_display(&mut self) {
        self.comp_snap = None;
        self.last_stretched = false;
        self.fixed_zoom_skips = 0;
        #[cfg(test)]
        if self.test_period_locked {
            return;
        }
        self.monitor = 0;
        self.nominal_checked = false;
        self.nominal_period = None;
        self.target_key = None;
    }

    fn seed_baseline(&mut self, comp: Option<compositor_stats::DetailedCounts>) {
        if self.comp_snap.is_none() && comp.is_some() {
            self.comp_snap = comp;
        }
    }

    fn note_boost_dropped(&mut self, comp: Option<compositor_stats::DetailedCounts>) {
        if comp.is_some() {
            self.comp_snap = comp;
        }
        self.fixed_zoom_skips = 0;
    }

    fn needs_boost(
        &mut self,
        from_zoom: bool,
        monitor_lookup: impl FnOnce() -> isize,
        display_lookup: impl FnOnce(isize) -> (Option<f64>, Option<snip_win::DisplayTargetKey>),
        sample_fn: impl FnOnce(
            Option<snip_win::DisplayTargetKey>,
        ) -> Option<compositor_stats::DetailedCounts>,
        qpc_freq: i64,
    ) -> bool {
        // Check the window's actual monitor before trusting cached fixed-rate skips: zooming
        // around a pointer on a neighbouring monitor can move the window's largest area across
        // the boundary after `Placed.screen` already switched. On the steady same-monitor path,
        // `ensure_nominal_with` stops after the cheap `MonitorFromWindow` handle comparison and
        // queries neither refresh rate nor display config nor compositor statistics.
        self.ensure_nominal_with(monitor_lookup, display_lookup);
        if from_zoom && self.fixed_zoom_skips > 0 {
            self.fixed_zoom_skips -= 1;
            return false;
        }
        if !from_zoom {
            self.fixed_zoom_skips = 0;
        }
        let Some(period) = self.nominal_period else {
            return false;
        };
        if qpc_freq <= 0 {
            return false;
        }
        let Some(now_comp) = sample_fn(self.target_key) else {
            return false;
        };
        let nominal_ticks = qpc_freq as f64 * period.as_secs_f64();
        let threshold = nominal_ticks * PIN_VRR_PERIOD_FACTOR;
        if now_comp.vblank_duration > 0 && (now_comp.vblank_duration as f64) > threshold {
            self.comp_snap = Some(now_comp);
            self.last_stretched = true;
            return true;
        }
        let Some(prev) = self.comp_snap else {
            self.comp_snap = Some(now_comp);
            return false;
        };
        let dr = now_comp.refreshes.wrapping_sub(prev.refreshes);
        if dr < 2 {
            return self.last_stretched;
        }
        self.comp_snap = Some(now_comp);
        let stretched = now_comp
            .presented_time
            .checked_sub(prev.presented_time)
            .filter(|&dt| dt > 0)
            .is_some_and(|dt| (dt as f64 / f64::from(dr)) > threshold);
        self.last_stretched = stretched;
        if !stretched && from_zoom {
            self.fixed_zoom_skips = FIXED_ZOOM_RECHECK_STEPS;
        }
        stretched
    }

    #[cfg(test)]
    fn set_nominal_for_test(&mut self, period: Option<std::time::Duration>) {
        self.nominal_checked = true;
        self.nominal_period = period;
        self.test_period_locked = true;
    }
}

/// Where a pin's view is and how it shows ([`place_view`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Placed {
    /// The view: the whole picture at its zoom, on the virtual desktop.
    pub(super) view: Rect,
    /// The bounds of the monitor it is used on (the pointer's at its last zoom or drag),
    /// to which a zoomed-in view larger than it is cut.
    pub(super) screen: Rect,
    /// The pin's window and its chrome's, on the virtual desktop.
    pub(super) window: Rect,
    pub(super) chrome: Rect,
    /// Where the picture's top-left pixel is in the pin's window: (0, 0) unless the view is
    /// cut, then up and left of it.
    pub(super) offset: Point,
    /// The chrome's window in the view's pixels when it is not the view the margin larger
    /// each side (a cut view's).
    pub(super) around: Option<Rect>,
}

/// No monitor's bounds: nothing is cut to it.
const UNBOUNDED: Rect = Rect {
    left: i32::MIN / 4,
    top: i32::MIN / 4,
    right: i32::MAX / 4,
    bottom: i32::MAX / 4,
};

/// How a pin's view `view` at `zoom` shows on `screen`, its chrome `margin` larger each side
/// ([`pin_windows`]): while it fits on `screen`, and always at 100 % and less (its picture's
/// own size or smaller, as a capture is), its window is the view; a zoomed-in view larger
/// than `screen` either way shows only its part there, in windows that stop growing with the
/// zoom, the picture moving inside.
pub(super) fn place_view(view: Rect, screen: Rect, margin: i32, zoom: f32) -> Placed {
    let cut_to = if zoom > 1.0 { screen } else { UNBOUNDED };
    let (window, chrome) = pin_windows(view, cut_to, margin);
    let cut = window != view;
    Placed {
        view,
        screen,
        window,
        chrome,
        offset: Point {
            x: view.left - window.left,
            y: view.top - window.top,
        },
        around: cut.then(|| chrome.translate(-view.left, -view.top)),
    }
}

/// A pin's chrome window and what it shows.
pub(super) struct ChromeWindow {
    pub(super) hwnd: HWND,
    pub(super) layer: PinChrome,
    /// The window over the badge that takes the mouse while the pin lets it through, made
    /// the first time it does ([`sync_badge`]).
    badge: Cell<Option<HWND>>,
}

impl Drop for ChromeWindow {
    fn drop(&mut self) {
        // SAFETY: our windows, on this thread; a window already gone with its owner only
        // makes the call fail.
        unsafe {
            if let Some(b) = self.badge.get() {
                let _ = DestroyWindow(b);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

impl PinState {
    fn note(&self, event: PinEvent) {
        self.notes.borrow_mut().push_back(Note::Event(event));
    }

    /// Commits the layer's changes; a failure (the graphics device may be lost) is logged
    /// and noted, so the manager's owner can make every pin again.
    pub(super) fn commit(&self, what: &str) {
        if let Err(e) = self.layer.commit() {
            self.failed(what, &e);
        }
    }

    /// Showing `what` failed with `e`: logged and noted ([`Note::Failed`]).
    pub(super) fn failed(&self, what: &str, e: &WinError) {
        warn!("pin: cannot show {what}: {e}");
        self.notes.borrow_mut().push_back(Note::Failed);
    }

    pub(super) fn trace_on(&self) -> bool {
        self.trace_active.get()
    }

    #[cfg(test)]
    fn has_motion_boost(&self) -> bool {
        let held = self.motion_boost.take();
        let has = held.is_some();
        self.motion_boost.set(held);
        has
    }

    fn has_drag_boost(&self) -> bool {
        let held = self.drag_boost.take();
        let has = held.is_some();
        self.drag_boost.set(held);
        has
    }

    #[cfg(test)]
    fn test_monitor_for_window(&self, hwnd: HWND) -> Option<(isize, Rect)> {
        let rect = window_rect(hwnd);
        if rect == Rect::default() {
            return None;
        }
        self.screens
            .borrow()
            .as_ref()
            .map(|l| {
                l.monitors()
                    .iter()
                    .filter_map(|m| m.bounds.intersect(&rect).map(|part| (part, m)))
                    .max_by_key(|(part, _)| u64::from(part.width()) * u64::from(part.height()))
                    .map(|(_, m)| m)
                    .unwrap_or_else(|| l.nearest(centre(rect)))
            })
            .map(|m| (m.id.0 as isize, m.bounds))
    }

    fn lookup_monitor(&self, hwnd: HWND) -> isize {
        #[cfg(test)]
        {
            if !self.test_screen_hz.borrow().is_empty()
                && let Some((id, _)) = self.test_monitor_for_window(hwnd)
            {
                return id;
            }
        }
        // SAFETY: plain handle lookup on our window.
        unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize
    }

    fn lookup_target_key(&self, mon: isize) -> Option<snip_win::DisplayTargetKey> {
        #[cfg(test)]
        {
            if !self.test_screen_hz.borrow().is_empty() {
                return Some(snip_win::DisplayTargetKey {
                    adapter_low: 0x3001,
                    adapter_high: 0,
                    vid_pn_source_id: mon as u32,
                    vid_pn_target_id: mon as u32,
                });
            }
        }
        snip_win::display_target_for_monitor(mon)
    }

    fn lookup_monitor_hz(&self, hwnd: HWND) -> Option<f64> {
        #[cfg(test)]
        {
            self.boost_hz_queries.set(self.boost_hz_queries.get() + 1);
            let map = self.test_screen_hz.borrow();
            if !map.is_empty() {
                let bounds = self
                    .test_monitor_for_window(hwnd)
                    .map(|(_, r)| r)
                    .unwrap_or_else(|| self.placed.get().screen);
                if let Some(&(_, hz)) = map.iter().find(|&&(r, _)| r == bounds) {
                    return Some(hz);
                }
            }
        }
        crate::late_latch::monitor_hz(hwnd)
    }

    fn sample_boost_comp(
        &self,
        target: Option<snip_win::DisplayTargetKey>,
    ) -> Option<compositor_stats::DetailedCounts> {
        #[cfg(test)]
        {
            self.boost_sample_queries
                .set(self.boost_sample_queries.get() + 1);
            if let Some(sampler) = self.boost_target_sampler.borrow_mut().as_mut() {
                return sampler(target);
            }
            if let Some(sample) = self.boost_samples.borrow_mut().pop_front() {
                return sample;
            }
        }
        compositor_stats::detailed_counts_for_target(target)
    }

    pub(super) fn set_trace(&self, trace: Option<PinTrace>) {
        self.trace_active.set(trace.is_some());
        self.trace.replace(trace);
    }

    pub(super) fn flush_trace(&self) {
        if !self.trace_active.get() {
            return;
        }
        if let Some(trace) = self.trace.borrow_mut().as_mut() {
            trace.flush();
        }
    }

    pub(super) fn record_trace(
        &self,
        hwnd: HWND,
        kind: PinTraceKind,
        msg_qpc: Option<i64>,
        place_qpc: Option<(i64, i64)>,
        commit_qpc: Option<(i64, i64)>,
    ) {
        let mut guard = self.trace.borrow_mut();
        let Some(trace) = guard.as_mut() else {
            return;
        };
        let freq = vblank_guard::qpc_freq();
        let rect = self.placed.get().window;
        let comp = match self.boost_gate.get().target_key() {
            Some(key) => compositor_stats::detailed_counts_for_target(Some(key)),
            None => compositor_stats::detailed_counts_for_window(hwnd),
        };
        trace.push(PinTraceRow {
            pin_id: self.id.get().0,
            event: 0,
            kind,
            msg_qpc: msg_qpc.unwrap_or_else(vblank_guard::qpc_now),
            place_start_qpc: place_qpc.map(|(a, _)| a),
            place_done_qpc: place_qpc.map(|(_, b)| b),
            commit_start_qpc: commit_qpc.map(|(a, _)| a),
            commit_done_qpc: commit_qpc.map(|(_, b)| b),
            present_done_qpc: None,
            present_id: None,
            sample: None,
            x: rect.left,
            y: rect.top,
            w: rect.width(),
            h: rect.height(),
            dcomp: self.layer.compositor_frame_stats(freq),
            comp,
        });
    }
}

/// A pin window and its state. Dropping it destroys the window.
pub(super) struct PinWindow {
    pub(super) hwnd: HWND,
    pub(super) state: Rc<PinState>,
}

impl PinWindow {
    /// Makes a hidden pin window with its DirectComposition layer, ready for a picture.
    pub(super) fn new(
        renderer: &Renderer,
        notes: &Notes,
        hints_left: &Rc<Cell<u8>>,
        painter: &Rc<RefCell<Option<Rc<Renderer>>>>,
        animate: bool,
    ) -> Result<Self, WinError> {
        let hwnd = create_window()?;
        let layer = match renderer.for_pin_window(hwnd.0 as isize) {
            Ok(l) => l,
            Err(e) => {
                // SAFETY: the window made above, on this thread, with no state attached.
                let _ = unsafe { DestroyWindow(hwnd) };
                return Err(e);
            }
        };
        // No window may have been there to hear a theme change: read the look afresh.
        let fresh = read_look();
        LOOK.set(Some(fresh));
        let look = ChromeLook { animate, ..fresh };
        let chrome = make_chrome(renderer, &layer, hwnd, scale_of(hwnd), look)
            .inspect_err(|e| warn!("pin: cannot make its chrome ahead: {e}"))
            .ok();
        let state = Rc::new(PinState {
            id: Cell::new(PinId(0)),
            layer,
            picture: Cell::new(Size::default()),
            zoom: Cell::new(1.0),
            placed: Cell::new(Placed::default()),
            screens: RefCell::new(None),
            painter: Rc::clone(painter),
            label_shown: Cell::new(false),
            opacity: Cell::new(100),
            grab: Cell::new(None),
            drag_boost: Cell::new(None),
            motion_boost: Cell::new(None),
            boost_extended: Cell::new(false),
            boost_gate: Cell::new(PinBoostGate::default()),
            hovered: Cell::new(false),
            tracked: Cell::new(false),
            settle_ticks: Cell::new(0),
            zoom_held: Cell::new(0),
            opacity_rest: Cell::new(0),
            through: Cell::new(false),
            follower: Cell::new(None),
            closing: Cell::new(false),
            hidden: Cell::new(false),
            covered: Cell::new(false),
            animate: Cell::new(animate),
            focused: Cell::new(false),
            hints_left: Rc::clone(hints_left),
            hint_up: Cell::new(false),
            pointer: Cell::new(Point::default()),
            button_hot: Cell::new(false),
            button_down: Cell::new(false),
            badge_hot: Cell::new(false),
            badge_down: Cell::new(false),
            chrome: RefCell::new(chrome),
            dropping: Cell::new(false),
            destroyed: Cell::new(false),
            trace: RefCell::new(None),
            trace_active: Cell::new(false),
            #[cfg(test)]
            boost_timer_arms: Cell::new(0),
            #[cfg(test)]
            boost_samples: RefCell::new(std::collections::VecDeque::new()),
            #[cfg(test)]
            boost_target_sampler: RefCell::new(None),
            #[cfg(test)]
            boost_sample_queries: Cell::new(0),
            #[cfg(test)]
            boost_hz_queries: Cell::new(0),
            #[cfg(test)]
            test_screen_hz: RefCell::new(Vec::new()),
            notes: Rc::clone(notes),
        });
        // The window procedure holds one count of the state until WM_NCDESTROY.
        let raw = Rc::into_raw(Rc::clone(&state));
        // SAFETY: our window, on this thread; the pointer is taken back in WM_NCDESTROY.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize) };
        Ok(PinWindow { hwnd, state })
    }

    /// Readies a window for a new pin `id` of `picture` pixels: 100 %, opaque, input on.
    pub(super) fn reset(&self, id: PinId, picture: Size, animate: bool) {
        let s = &self.state;
        kill_timers(self.hwnd);
        s.id.set(id);
        s.picture.set(picture);
        s.zoom.set(1.0);
        s.placed.set(Placed::default());
        s.screens.replace(None);
        s.label_shown.set(false);
        s.opacity.set(100);
        s.drag_boost.take();
        s.motion_boost.take();
        s.boost_extended.set(false);
        let mut gate = s.boost_gate.get();
        gate.invalidate_display();
        s.boost_gate.set(gate);
        s.grab.set(None);
        s.hovered.set(false);
        s.tracked.set(false);
        s.settle_ticks.set(0);
        s.zoom_held.set(0);
        s.opacity_rest.set(0);
        s.through.set(false);
        s.follower.set(None);
        s.closing.set(false);
        s.hidden.set(false);
        s.animate.set(animate);
        s.focused.set(false);
        s.hint_up.set(false);
        s.button_hot.set(false);
        s.button_down.set(false);
        s.badge_hot.set(false);
        s.badge_down.set(false);
        s.flush_trace();
        s.set_trace(PinTrace::for_pin(id.0));
        set_click_through(self.hwnd, false);
        sync_badge(self.hwnd, s);
    }

    /// Refreshes the boost gate's cached monitor, nominal refresh period, and target-matched
    /// compositor baseline once the pin window is placed on its monitor.
    pub(super) fn refresh_boost_gate(&self) {
        let mut gate = self.state.boost_gate.get();
        if gate.check_monitor_changed_with(|| self.state.lookup_monitor(self.hwnd))
            || !gate.has_baseline()
        {
            gate.ensure_nominal_with(
                || self.state.lookup_monitor(self.hwnd),
                |m| {
                    (
                        self.state.lookup_monitor_hz(self.hwnd),
                        self.state.lookup_target_key(m),
                    )
                },
            );
            let key = gate.target_key();
            gate.seed_baseline(compositor_stats::detailed_counts_for_target(key));
        }
        self.state.boost_gate.set(gate);
    }

    /// Puts the window at `rect` on the virtual desktop and shows it without taking the
    /// focus: on top of every topmost window, or directly under `below` (our own window).
    /// The window alone: its chrome, left under it, follows ([`show_chrome_over`]).
    pub(super) fn show_at(&self, rect: Rect, below: Option<HWND>, show: bool) {
        let after = below.unwrap_or(HWND_TOPMOST);
        let visibility = if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
        // SAFETY: our window; plain values.
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                Some(after),
                rect.left,
                rect.top,
                rect.width() as i32,
                rect.height() as i32,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | visibility,
            )
        };
    }

    /// Hides the window and lets go of its picture, for reuse; no timer of the pin it was
    /// is left to fire.
    pub(super) fn park(&self) {
        kill_timers(self.hwnd);
        self.state.flush_trace();
        self.state.set_trace(None);
        self.state.drag_boost.take();
        self.state.motion_boost.take();
        self.state.boost_extended.set(false);
        let mut gate = self.state.boost_gate.get();
        gate.invalidate_display();
        self.state.boost_gate.set(gate);
        self.state.grab.set(None);
        if let Some(c) = self.state.chrome.borrow().as_ref() {
            let _ = c.layer.hide_now();
            // SAFETY: our windows, on this thread.
            unsafe {
                let _ = ShowWindow(c.hwnd, SW_HIDE);
                if let Some(b) = c.badge.get() {
                    let _ = ShowWindow(b, SW_HIDE);
                }
            }
        }
        self.state.follower.set(None);
        // SAFETY: our window, on this thread.
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        if let Err(e) = self
            .state
            .layer
            .clear()
            .and_then(|()| self.state.layer.commit())
        {
            warn!("pin: cannot clear a window for reuse: {e}");
        }
    }

    /// The window's rect on the virtual desktop.
    pub(super) fn rect(&self) -> Rect {
        window_rect(self.hwnd)
    }
}

impl Drop for PinWindow {
    fn drop(&mut self) {
        self.state.drag_boost.take();
        self.state.motion_boost.take();
        self.state.boost_extended.set(false);
        let mut gate = self.state.boost_gate.get();
        gate.invalidate_display();
        self.state.boost_gate.set(gate);
        self.state.dropping.set(true);
        if self.state.destroyed.get() {
            // Its handle may name another window by now.
            return;
        }
        // SAFETY: our window, on this thread; WM_NCDESTROY lets go of the state's count.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Starts closing the pin of `hwnd`'s state: gone for input at once, then a fade of
/// [`motion::FAST_MS`] played by the compositor (or nothing, with animations off), after
/// which [`Note::Gone`] tells the manager.
pub(super) fn start_close(hwnd: HWND, s: &PinState) {
    if s.closing.get() {
        return;
    }
    s.closing.set(true);
    set_click_through(hwnd, true);
    cancel_drag(s);
    // SAFETY: releasing the mouse is harmless when this window does not hold it.
    let _ = unsafe { ReleaseCapture() };
    cancel_hint(hwnd, s, false);
    let id = s.id.get();
    s.note(PinEvent::Closing(id));
    s.button_hot.set(false);
    s.button_down.set(false);
    // SAFETY: our window's timer, on this thread; one not set only makes the call fail.
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_TIP) };
    sync_badge(hwnd, s);
    if let Some(c) = s.chrome.borrow().as_ref() {
        // The button, label and hint leave with the pin, not before it.
        let _ = c.layer.close();
    }
    // A hidden pin is out of sight already: it goes at once.
    if s.animate.get() && !s.hidden.get() {
        let size = window_rect(hwnd).size();
        let opacity = f32::from(s.opacity.get()) / 100.0;
        let ms = motion::FAST_MS as u32 + 17;
        boost_motion(hwnd, s, ms, false);
        let msg_qpc = s.trace_on().then(vblank_guard::qpc_now);
        let faded = s
            .layer
            .fade_out(size, opacity)
            .and_then(|()| {
                let cs = s.trace_on().then(vblank_guard::qpc_now);
                let r = s.layer.commit();
                let ce = s.trace_on().then(vblank_guard::qpc_now);
                if r.is_ok() {
                    s.record_trace(hwnd, PinTraceKind::Close, msg_qpc, None, cs.zip(ce));
                }
                r
            })
            .inspect_err(|e| s.failed("its close", e));
        s.flush_trace();
        // A grace frame or two after the curve, so its last frame has shown.
        // SAFETY: our window, on this thread; no callback, so WM_TIMER is posted to it.
        if faded.is_ok() && unsafe { SetTimer(Some(hwnd), TIMER_CLOSED, ms, None) } != 0 {
            return;
        }
    }
    let _ = s.layer.commit();
    s.flush_trace();
    hide_windows(hwnd, s);
    s.notes.borrow_mut().push_back(Note::Gone(id));
}

/// Hides the pin with the others (the tray's and its menu's "Hide pins"): it takes no input
/// from now (no hover, so no zone or hint either), its button, label and hint go, and it
/// fades out as a pin closing does (with `animate`, else at once), its windows then out of
/// sight. It keeps its place, zoom, opacity and click-through for [`show`].
pub(super) fn hide(hwnd: HWND, s: &PinState, animate: bool) {
    if s.closing.get() || s.hidden.replace(true) {
        return;
    }
    set_click_through(hwnd, true);
    let dragging = cancel_drag(s);
    if dragging || s.button_down.get() || s.badge_down.get() {
        // SAFETY: releasing the mouse is harmless when this window does not hold it.
        let _ = unsafe { ReleaseCapture() };
    }
    cancel_hint(hwnd, s, false);
    // SAFETY: our window's timer, on this thread; one not set only makes the call fail.
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_TIP) };
    s.button_hot.set(false);
    s.button_down.set(false);
    s.badge_hot.set(false);
    s.badge_down.set(false);
    if s.hovered.replace(false) {
        s.note(PinEvent::HoverLeave(s.id.get()));
    }
    sync_badge(hwnd, s);
    // Its glow and lift settle now, so it comes back at rest.
    sync_chrome(s);
    if let Some(c) = s.chrome.borrow().as_ref() {
        let _ = c.layer.close();
    }
    if animate && s.animate.get() {
        let size = window_rect(hwnd).size();
        let opacity = f32::from(s.opacity.get()) / 100.0;
        let ms = motion::FAST_MS as u32 + 17;
        boost_motion(hwnd, s, ms, false);
        let faded = s
            .layer
            .fade_out(size, opacity)
            .and_then(|()| s.layer.commit())
            .inspect_err(|e| s.failed("its hiding", e));
        // SAFETY: our window, on this thread; no callback, so WM_TIMER is posted to it.
        if faded.is_ok() && unsafe { SetTimer(Some(hwnd), TIMER_HIDDEN, ms, None) } != 0 {
            return;
        }
    }
    s.commit("its hiding");
    hide_windows(hwnd, s);
}

/// Shows a pin hidden by [`hide`] again, where it was, at its zoom and opacity, taking the
/// mouse as before (or letting it through, as before): its windows come back in their
/// place in the Z order and it fades in as a pin appears (with animations on). `visible`:
/// the manager shows its windows.
pub(super) fn show(hwnd: HWND, s: &PinState, visible: bool) {
    if s.closing.get() || !s.hidden.replace(false) {
        return;
    }
    // SAFETY: our window's timer, on this thread; one not set only makes the call fail.
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_HIDDEN) };
    set_click_through(hwnd, s.through.get());
    if visible {
        // SAFETY: our windows, on this thread; shown without being activated, where they
        // were in the Z order.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
            if let Some(c) = s.chrome.borrow().as_ref() {
                let _ = ShowWindow(c.hwnd, SW_SHOWNA);
            }
        }
    }
    let size = window_rect(hwnd).size();
    let opacity = f32::from(s.opacity.get()) / 100.0;
    let shown = if s.animate.get() {
        boost_motion(hwnd, s, BOOST_MS, false);
        s.layer.fade_in(size, opacity)
    } else {
        s.layer.unfade(opacity)
    };
    if let Err(e) = shown {
        s.failed("its showing", &e);
    }
    sync_badge(hwnd, s);
    sync_chrome(s);
    s.commit("its showing");
}

/// A capture's overlay window `owner` comes over the pin (state `s`), and its frozen picture leaves
/// the chrome out: the chrome's window is owned by `owner` from now, so Windows keeps it
/// just above the overlay however the overlay is raised or activated, and it can fade out
/// there ([`fade_cover`]) instead of vanishing at once. The badge's window, which takes the
/// mouse, hides meanwhile. Until [`uncover`].
pub(super) fn cover(s: &PinState, owner: HWND) {
    let chrome = s.chrome.borrow();
    let Some(c) = chrome.as_ref() else { return };
    // Lent already (at the prefix, [`super::PinManager::cover`]): nothing to do.
    // SAFETY: a plain query of our window.
    if s.covered.replace(true) && unsafe { GetWindow(c.hwnd, GW_OWNER) }.is_ok_and(|o| o == owner) {
        return;
    }
    set_owner(c.hwnd, owner);
    if let Some(b) = c.badge.get() {
        // SAFETY: our window, on this thread.
        let _ = unsafe { ShowWindow(b, SW_HIDE) };
    }
}

/// The chrome of the pin `hwnd` fades out (`covered`) or back in ([`PinChrome::cover`]),
/// from the next commit, committed here; back in, it lets go of the fade once that has
/// played ([`PinChrome::settle_cover`], at [`TIMER_COVER`]).
pub(super) fn fade_cover(hwnd: HWND, s: &PinState, covered: bool) {
    let faded = s.chrome.borrow().as_ref().map(|c| c.layer.cover(covered));
    commit_cover(hwnd, s, faded);
}

/// Commits what [`fade_cover`] or [`PinChrome::settle_cover`] did; a fade back in still
/// playing is settled at [`TIMER_COVER`], a frame after its end.
fn commit_cover(hwnd: HWND, s: &PinState, done: Option<Result<Option<Duration>, WinError>>) {
    match done {
        Some(Ok(left)) => {
            if let Some(left) = left {
                let ms =
                    u32::try_from(left.as_millis()).map_or(u32::MAX, |ms| ms.saturating_add(17));
                // SAFETY: our window, on this thread; no callback, so WM_TIMER is posted to
                // it. Set again, it is replaced.
                unsafe { SetTimer(Some(hwnd), TIMER_COVER, ms, None) };
            }
            s.commit("its frame under the overlay");
        }
        Some(Err(e)) => s.failed("its frame under the overlay", &e),
        None => {}
    }
}

/// The overlay has gone: the chrome's window is the pin's again, put back directly above it
/// in the Z order (where the overlay had taken it), with the badge's window over it as before,
/// and the pin takes the pointer, at `pointer`, again ([`regain_pointer`]).
pub(super) fn uncover(hwnd: HWND, s: &PinState, pointer: Option<Point>) {
    if !s.covered.replace(false) {
        return;
    }
    let chrome = s.chrome.borrow();
    let Some(c) = chrome.as_ref() else { return };
    set_owner(c.hwnd, hwnd);
    let (after, z) = directly_above(hwnd, c.hwnd);
    // Shown with the pin, should the overlay's windows have taken it out of sight as they hid.
    // SAFETY: plain queries of our windows.
    let lost = !s.closing.get()
        && !s.hidden.get()
        && unsafe { IsWindowVisible(hwnd).as_bool() && !IsWindowVisible(c.hwnd).as_bool() };
    let show = if lost {
        SWP_SHOWWINDOW
    } else {
        SET_WINDOW_POS_FLAGS(0)
    };
    if after.is_some() || lost {
        // SAFETY: our window; plain values.
        let _ = unsafe {
            SetWindowPos(
                c.hwnd,
                after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | z | show,
            )
        };
    }
    drop(chrome);
    if sync_badge(hwnd, s) {
        s.commit("its badge");
    }
    regain_pointer(hwnd, s, pointer);
}

/// Whether `msg` asks the window to close the way Windows closes windows: Alt+F4 (which
/// Windows turns into `SC_CLOSE`), the system command, `WM_CLOSE` from anyone. The pin
/// takes it as its own close, with its fade; the window is never destroyed by it.
fn is_close_request(msg: u32, wp: WPARAM) -> bool {
    msg == WM_CLOSE || (msg == WM_SYSCOMMAND && (wp.0 & 0xfff0) == SC_CLOSE as usize)
}

/// Hides the pin's window and its chrome's (whose frame would stay without it).
fn hide_windows(hwnd: HWND, s: &PinState) {
    drop_motion_boost(hwnd, s);
    // SAFETY: our windows, on this thread.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        if let Some(c) = s.chrome.borrow().as_ref() {
            let _ = ShowWindow(c.hwnd, SW_HIDE);
        }
    }
}

/// Holds a compositor clock boost for `ms` ms while a pin zooms or plays a DirectComposition
/// animation on a VRR / DRR display, skipping both boost acquisition and timer arming on
/// fixed-rate desktops. Repeated events while already boosted mark [`PinState::boost_extended`]
/// so [`TIMER_BOOST`] stays active without resetting `SetTimer` on every zoom step.
fn boost_motion(hwnd: HWND, s: &PinState, ms: u32, from_zoom: bool) {
    if s.has_drag_boost() {
        return;
    }
    let holding = {
        let held = s.motion_boost.take();
        let has = held.is_some();
        s.motion_boost.set(held);
        has
    };
    if holding {
        s.boost_extended.set(true);
        return;
    }
    let mut gate = s.boost_gate.get();
    let need = gate.needs_boost(
        from_zoom,
        || s.lookup_monitor(hwnd),
        |m| (s.lookup_monitor_hz(hwnd), s.lookup_target_key(m)),
        |key| s.sample_boost_comp(key),
        vblank_guard::qpc_freq(),
    );
    s.boost_gate.set(gate);
    if !need {
        return;
    }
    if let Some(held) = snip_render::ClockBoost::start() {
        // SAFETY: our window, on this thread; periodic timer extended via `boost_extended`.
        if unsafe { SetTimer(Some(hwnd), TIMER_BOOST, ms, None) } != 0 {
            #[cfg(test)]
            s.boost_timer_arms.set(s.boost_timer_arms.get() + 1);
            s.boost_extended.set(false);
            s.motion_boost.set(Some(held));
        }
    }
}

/// Drops any active [`PinState::motion_boost`] and cancels [`TIMER_BOOST`]. No-op (zero
/// syscalls) when no motion boost is held.
fn drop_motion_boost(hwnd: HWND, s: &PinState) {
    s.boost_extended.set(false);
    if s.motion_boost.take().is_some() {
        // SAFETY: our window's timer, on this thread.
        let _ = unsafe { KillTimer(Some(hwnd), TIMER_BOOST) };
        let mut gate = s.boost_gate.get();
        gate.note_boost_dropped(s.sample_boost_comp(gate.target_key()));
        s.boost_gate.set(gate);
    }
}

/// The chrome shows what the pin's state asks: the ring's glow while it is hovered, dragged
/// or has the focus, the close button while it is hovered, the button's own hover and
/// press. Shown from the next commit.
pub(super) fn sync_chrome(s: &PinState) {
    let chrome = s.chrome.borrow();
    let Some(c) = chrome.as_ref() else { return };
    if s.closing.get() {
        return;
    }
    let hovered = s.hovered.get() || s.grab.get().is_some();
    let shown = c
        .layer
        .show(hovered || s.focused.get(), hovered)
        .and_then(|()| {
            c.layer
                .button_state(s.button_hot.get(), s.button_down.get())
        });
    if let Err(e) = shown {
        warn!("pin: cannot show its chrome: {e}");
    }
}

/// The chrome's look now: Windows' theme and accent, and the pin's animation setting.
pub(super) fn chrome_look(s: &PinState) -> ChromeLook {
    ChromeLook {
        animate: s.animate.get(),
        ..current_look()
    }
}

thread_local! {
    /// Windows' theme and accent as last read ([`current_look`]): reading them makes a WinRT
    /// `UISettings` and reads the registry, too slow for every pin and every zoom notch. Every
    /// pin window hears the broadcasts that change them and forgets it ([`forget_look`]); a
    /// window made afresh reads it again, as no window may have been there to hear them.
    static LOOK: Cell<Option<ChromeLook>> = const { Cell::new(None) };
    /// The contrast theme's generation [`LOOK`] was read with ([`snip_render::contrast::heard`]).
    static CONTRAST_SEEN: Cell<u32> = Cell::new(snip_render::contrast::generation());
}

/// Windows' theme and accent now, animated: as last read, unless a broadcast said they may
/// have changed since.
fn current_look() -> ChromeLook {
    if let Some(look) = LOOK.get() {
        return look;
    }
    let look = read_look();
    LOOK.set(Some(look));
    look
}

/// Windows' theme and accent, read now, animated: in High Contrast, its highlight colours
/// for the accent and the colour on it.
fn read_look() -> ChromeLook {
    let dark = snip_win::is_dark_mode();
    // The kept contrast theme ([`snip_render::contrast`]) while one is on: its Highlight
    // and HighlightText.
    let contrast = snip_render::contrast::current();
    let (accent, on_accent) = match contrast {
        Some(c) => (c.highlight, c.highlight_text),
        None => {
            let accent = snip_win::accent_color_for_theme(dark);
            (accent, text_on_accent(accent))
        }
    };
    ChromeLook {
        dark,
        accent,
        on_accent,
        high_contrast: contrast.is_some(),
        animate: true,
    }
}

/// A window of ours heard `msg`: after one that may change Windows' theme or accent the look
/// is read again when next needed. (The overlay drops its own cache on the same messages.)
fn forget_look(msg: u32) {
    let contrast = CONTRAST_SEEN.with(|seen| {
        let mut g = seen.get();
        let heard = snip_render::contrast::heard(msg, &mut g);
        seen.set(g);
        heard
    });
    if contrast
        || matches!(
            msg,
            WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED | WM_THEMECHANGED
        )
    {
        LOOK.set(None);
    }
}

/// Makes the chrome of the pin window `pin` (whose layer is `layer`): its window, owned by
/// the pin's and hidden, and what it shows, at `scale` percent in `look`.
pub(super) fn make_chrome(
    renderer: &Renderer,
    layer: &PinLayer,
    pin: HWND,
    scale: u32,
    look: ChromeLook,
) -> Result<ChromeWindow, WinError> {
    let hwnd = create_chrome_window()?;
    set_owner(hwnd, pin);
    match renderer.pin_chrome(layer, hwnd.0 as isize, scale, look) {
        Ok(layer) => Ok(ChromeWindow {
            hwnd,
            layer,
            badge: Cell::new(None),
        }),
        Err(e) => {
            // SAFETY: the window made above, on this thread.
            let _ = unsafe { DestroyWindow(hwnd) };
            Err(e)
        }
    }
}

/// The window's scale, in percent.
pub(super) fn scale_of(hwnd: HWND) -> u32 {
    // SAFETY: a plain query; a bad handle gives 0.
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    (dpi * 100 + 48) / 96
}

/// The close button's place in the pin window, while the chrome shows it (none on a pin
/// too small for one).
fn close_button(hwnd: HWND, s: &PinState) -> Option<Rect> {
    let chrome = s.chrome.borrow();
    let c = chrome.as_ref().filter(|_| !s.closing.get())?;
    // At the view's top-right corner, which a cut view's window may not reach.
    let placed = s.placed.get();
    pin_close_button(placed.view.size(), scale_of(hwnd), c.layer.small())
        .map(|b| b.translate(placed.offset.x, placed.offset.y))
}

/// The pointer is at `client` in the pin: the close button lights or goes dark.
fn track_button(hwnd: HWND, s: &PinState, client: Option<Point>) {
    let hot = match (client, close_button(hwnd, s)) {
        (Some(p), Some(b)) => s.grab.get().is_none() && b.contains(p),
        _ => false,
    };
    if s.button_hot.replace(hot) != hot {
        sync_chrome(s);
        s.commit("its close button");
    }
}

/// Makes the chrome window of the pin window `owner`: owned by it (always just above
/// it), click-through, never activated, left out of captures, hidden.
pub(super) fn create_chrome_window() -> Result<HWND, WinError> {
    // SAFETY: no module name: the handle of this program, which is never freed.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::new("pin: GetModuleHandleW", e.code().0))?;
    let instance = HINSTANCE::from(module);
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(chrome_wndproc),
        hInstance: instance,
        lpszClassName: CHROME_CLASS,
        ..Default::default()
    };
    // SAFETY: `wc` is complete and its strings are static.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let e = windows::core::Error::from_thread();
        if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(WinError::new("pin: RegisterClassExW (chrome)", e.code().0));
        }
    }
    // SAFETY: the class is registered; its strings are static.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW
                | WS_EX_TOPMOST
                | WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_NOACTIVATE,
            CHROME_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|e| WinError::new("pin: CreateWindowExW (chrome)", e.code().0))?;
    // SAFETY: our window; plain values.
    let _ = unsafe {
        SetLayeredWindowAttributes(
            hwnd,
            windows::Win32::Foundation::COLORREF(0),
            255,
            LWA_ALPHA,
        )
    };
    snip_win::leave_out_of_captures(hwnd);
    Ok(hwnd)
}

/// Whether `hwnd` is a chrome window ([`create_chrome_window`]).
pub(super) fn is_chrome_window(hwnd: HWND) -> bool {
    let mut buf = [0u16; 32];
    // SAFETY: the stack buffer is valid for its slice length, which the call is given.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    let class = &buf[..usize::try_from(n).unwrap_or(0).min(buf.len())];
    // SAFETY: a static, nul-terminated class name.
    class == unsafe { CHROME_CLASS.as_wide() }
}

/// Owns `chrome` by `owner`, so it stays just above the pin (and goes with it).
pub(super) fn set_owner(chrome: HWND, owner: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::GWLP_HWNDPARENT;
    // SAFETY: our windows, on this thread; a popup's "parent" slot is its owner.
    unsafe { SetWindowLongPtrW(chrome, GWLP_HWNDPARENT, owner.0 as isize) };
}

/// The chrome window's procedure: it shows only, and takes no input.
extern "system" fn chrome_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCCALCSIZE => LRESULT(0),
        // SAFETY: the default handling of our own window's message.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Shows the chrome window at `rect` (round the pin, [`Placed::chrome`]) without taking the
/// focus: just above the pin, as its owner keeps it.
pub(super) fn show_chrome_at(chrome: HWND, rect: Rect, show: bool) {
    // Already there and shown (or hidden) as asked, as at each hover and zoom notch once the
    // pin has moved it along: no window call.
    // SAFETY: a plain query of our window.
    if window_rect(chrome) == rect && unsafe { IsWindowVisible(chrome) }.as_bool() == show {
        return;
    }
    let visibility = if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
    // SAFETY: our window; plain values.
    let _ = unsafe {
        SetWindowPos(
            chrome,
            None,
            rect.left,
            rect.top,
            rect.width() as i32,
            rect.height() as i32,
            SWP_NOACTIVATE | SWP_NOZORDER | visibility,
        )
    };
}

/// How to put the chrome window `chrome` directly above its pin's window `pin` in the Z
/// order: the window to go under (the one over the pin) with the flag for that call, or no
/// change of the Z order when it is there already. The owner is never moved along.
fn directly_above(pin: HWND, chrome: HWND) -> (Option<HWND>, SET_WINDOW_POS_FLAGS) {
    // SAFETY: a plain query; none above gives an error.
    let above = unsafe { GetWindow(pin, GW_HWNDPREV) }
        .ok()
        .filter(|h| !h.is_invalid());
    match above {
        Some(h) if h == chrome => (None, SWP_NOZORDER),
        Some(h) => (Some(h), SWP_NOOWNERZORDER),
        None => (Some(HWND_TOP), SWP_NOOWNERZORDER),
    }
}

/// Shows a new pin's chrome window at `rect` (round the pin `pin`, [`Placed::chrome`]),
/// without taking the focus, directly above the pin in the Z order. The
/// pin's own show ([`PinWindow::show_at`]) moves the pin alone, to the top or under a
/// capture's overlay: above its chrome, made before it. Left there (Windows keeps an owned
/// window above its owner only in calls that move both), the picture covered what the
/// chrome shows over it, the close button, the hint and the badge's inner part, until the
/// pin was next activated. One window call, as [`show_chrome_at`]'s.
pub(super) fn show_chrome_over(chrome: HWND, pin: HWND, rect: Rect, show: bool) {
    let (after, z) = directly_above(pin, chrome);
    let visibility = if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
    // SAFETY: our window; plain values.
    let _ = unsafe {
        SetWindowPos(
            chrome,
            after,
            rect.left,
            rect.top,
            rect.width() as i32,
            rect.height() as i32,
            SWP_NOACTIVATE | z | visibility,
        )
    };
}

/// Shows a new pin's window at `rect` on the virtual desktop and its chrome window at
/// `chrome_rect` round it ([`Placed`]), in one call to Windows, without taking the focus: the pin on
/// top of every topmost window, or directly under `below` (our own window), its chrome
/// directly above it, as [`PinWindow::show_at`] then [`show_chrome_over`] leave them. With
/// `keep_chrome_z` the chrome stays where it is in the Z order, as [`show_chrome_at`]
/// leaves it. One call takes Windows' window lock once, not twice, and both windows show in
/// the same frame. False when Windows refuses the batch: nothing was shown, and the caller
/// shows each window by itself.
pub(super) fn show_with_chrome(
    pin: HWND,
    chrome: HWND,
    rect: Rect,
    chrome_rect: Rect,
    below: Option<HWND>,
    keep_chrome_z: bool,
    show: bool,
) -> bool {
    let visibility = if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
    let flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | visibility;
    let top = below.unwrap_or(HWND_TOPMOST);
    // The chrome first, where the pin would go; then the pin directly under it.
    let (chrome_after, chrome_flags, pin_after) = if keep_chrome_z {
        (None, flags | SWP_NOZORDER, top)
    } else {
        (Some(top), flags, chrome)
    };
    let (w, h) = (rect.width() as i32, rect.height() as i32);
    // SAFETY: our windows, on this thread; plain values. A failed batch is let go of by
    // Windows.
    unsafe {
        BeginDeferWindowPos(2)
            .and_then(|d| {
                DeferWindowPos(
                    d,
                    chrome,
                    chrome_after,
                    chrome_rect.left,
                    chrome_rect.top,
                    chrome_rect.width() as i32,
                    chrome_rect.height() as i32,
                    chrome_flags,
                )
            })
            .and_then(|d| DeferWindowPos(d, pin, Some(pin_after), rect.left, rect.top, w, h, flags))
            .and_then(|d| EndDeferWindowPos(d))
    }
    .is_ok()
}

/// Zooms the pin `notches` steps around `anchor` (on the virtual desktop): the zoom keys.
pub(super) fn zoom_by(hwnd: HWND, s: &PinState, notches: i32, anchor: Point) {
    let zoom = pin_zoom_step(
        s.zoom.get(),
        notches,
        min_zoom(hwnd, s),
        max_zoom(s, anchor),
    );
    set_zoom(hwnd, s, zoom, anchor);
}

/// The pin's largest zoom on the monitor at `anchor` ([`pin_max_zoom`]): its whole picture
/// still fits on it. That monitor is the one a view larger than it is cut to
/// ([`set_zoom`]), found in the monitors as last read, so a zoom step asks Windows nothing.
pub(super) fn max_zoom(s: &PinState, anchor: Point) -> f32 {
    pin_max_zoom(s.picture.get(), screen_at(s, anchor).size())
}

/// A pin keeps its physical size on a higher-DPI monitor. If it is already below the
/// new 48 DIP limit, hold there on a turn out and let each turn in take one step.
pub(super) fn min_zoom(hwnd: HWND, s: &PinState) -> f32 {
    pin_min_zoom(s.picture.get(), scale_of(hwnd)).min(s.zoom.get())
}

/// Ctrl+wheel (or a touchpad pinch) moved `delta` units over the pin, with the pointer at
/// `anchor`: it zooms by every unit ([`pin_zoom_wheel`]), so a smooth wheel or a pinch
/// follows the hand and a notch is one step. Where the zoom holds (at its least, where the
/// picture fills its monitor ([`max_zoom`]), or in the stop at 100 %) the news comes all the
/// same, so the label shows where it stands.
fn wheel_zoom(hwnd: HWND, s: &PinState, delta: i32, anchor: Point) {
    let (zoom, held) = pin_zoom_wheel(
        s.zoom.get(),
        delta,
        s.zoom_held.get(),
        min_zoom(hwnd, s),
        max_zoom(s, anchor),
    );
    s.zoom_held.set(held);
    if zoom == s.zoom.get() {
        if delta != 0 {
            let placed = s.placed.get();
            let labelled = zoom_label(s, &placed, zoom);
            if labelled {
                s.commit("its zoom label");
            }
            s.label_shown.set(labelled);
            s.note(PinEvent::Zoomed {
                id: s.id.get(),
                zoom,
                rect: placed.window,
            });
        }
        return;
    }
    set_zoom(hwnd, s, zoom, anchor);
}

/// Sets the pin's zoom to `zoom` around `anchor`, at once: the picture's scale and place,
/// its chrome's layout and the zoom label in one commit, the window and its chrome's window
/// (when they change) in one window batch, so the picture, its window, its frame and its
/// label change together. A zoomed-in view larger than the pointer's monitor shows only its
/// part there ([`place_view`]): its windows stop growing, and once the view covers the
/// monitor a step moves no window at all, only the picture inside, so nothing can show the
/// window's move and the compositor's change in different frames. There is no glide: below
/// that, the window's size and the compositor's scale cannot be made to land in the same
/// frame all through one, and a smooth wheel or a pinch moves in small steps anyway. While
/// the pin is dragged, the drag keeps holding the same point of the picture.
pub(super) fn set_zoom(hwnd: HWND, s: &PinState, zoom: f32, anchor: Point) {
    let msg_qpc = s.trace_on().then(vblank_guard::qpc_now);
    let old = s.zoom.get();
    if zoom == old {
        return;
    }
    let was = placed_now(hwnd, s);
    let screen = screen_at(s, anchor);
    let before = was.view;
    let view = pin_zoom_around(before, s.picture.get(), zoom, anchor);
    s.zoom.set(zoom);
    if let Some(mut drag) = s.grab.get() {
        drag.at = zoomed_point(drag.at, before, view, anchor, zoom / old);
        s.grab.set(Some(drag));
    }
    let placed = place_view(view, screen, margin_of(s), zoom);
    s.placed.set(placed);
    if let Err(e) = s.layer.set_zoom(zoom, placed.offset) {
        warn!("pin: cannot zoom: {e}");
    }
    {
        let chrome = s.chrome.borrow();
        if let Some(c) = chrome.as_ref() {
            // Laid out for the new size before the commit, so the ring moves with it.
            let _ = c.layer.layout(
                None,
                view.size(),
                placed.around,
                scale_of(hwnd),
                chrome_look(s),
            );
        }
    }
    let labelled = zoom_label(s, &placed, zoom);
    let mut place_qpc = None;
    if placed.window != was.window || placed.chrome != was.chrome {
        let ps = s.trace_on().then(vblank_guard::qpc_now);
        place(hwnd, s, placed.window, placed.chrome, true);
        let pe = s.trace_on().then(vblank_guard::qpc_now);
        place_qpc = ps.zip(pe);
    } else if s.through.get() {
        // The badge moved with the picture inside a window that stayed.
        sync_badge(hwnd, s);
    }
    boost_motion(hwnd, s, BOOST_MS, true);
    let cs = s.trace_on().then(vblank_guard::qpc_now);
    s.commit("the zoom");
    let ce = s.trace_on().then(vblank_guard::qpc_now);
    s.record_trace(hwnd, PinTraceKind::Zoom, msg_qpc, place_qpc, cs.zip(ce));
    s.label_shown.set(labelled);
    s.note(PinEvent::Zoomed {
        id: s.id.get(),
        zoom,
        rect: placed.window,
    });
}

/// Shows the pin's zoom, `zoom`, in its label, laid out for `placed` (on the pin's monitor),
/// from the next commit: the zoom's own. False when it cannot here (no chrome, or nothing
/// handed to paint it with yet): the manager shows it then ([`super::PinManager::show_label`]).
fn zoom_label(s: &PinState, placed: &Placed, zoom: f32) -> bool {
    let painter = s.painter.borrow();
    let Some(renderer) = painter.as_ref() else {
        return false;
    };
    let chrome = s.chrome.borrow();
    let Some(c) = chrome.as_ref() else {
        return false;
    };
    let mut buf = [0u8; 12];
    let text = percent_text(&mut buf, (zoom * 100.0).round() as u32);
    let monitor = label_monitor(s, placed).translate(-placed.chrome.left, -placed.chrome.top);
    match c.layer.label(renderer, text, monitor) {
        Ok(()) => true,
        Err(e) => {
            s.failed("its zoom label", &e);
            false
        }
    }
}

/// `percent` followed by `%`, as the label shows a zoom ("150%"), written into `buf`
/// rather than a new string at each zoom step.
pub(super) fn percent_text(buf: &mut [u8; 12], percent: u32) -> &str {
    let mut digits = [0u8; 10];
    let mut n = percent;
    let mut len = 0;
    loop {
        digits[len] = b'0' + (n % 10) as u8;
        len += 1;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for (i, d) in digits[..len].iter().rev().enumerate() {
        buf[i] = *d;
    }
    buf[len] = b'%';
    std::str::from_utf8(&buf[..=len]).unwrap_or("%")
}

/// The monitor the label of a pin placed as `placed` stays on: the one it is cut to, else
/// the one most of its window is on.
fn label_monitor(s: &PinState, placed: &Placed) -> Rect {
    if placed.around.is_some() {
        return placed.screen;
    }
    with_screens(s, |l| most_of(l, placed.window).map(|m| m.bounds))
        .flatten()
        .unwrap_or(UNBOUNDED)
}

/// The monitor of `layout` that most of `rect` is on; none when it is on none.
fn most_of(layout: &Layout, rect: Rect) -> Option<&Monitor> {
    layout
        .monitors()
        .iter()
        .filter_map(|m| m.bounds.intersect(&rect).map(|part| (part, m)))
        .max_by_key(|(part, _)| u64::from(part.width()) * u64::from(part.height()))
        .map(|(_, monitor)| monitor)
}

/// Runs `f` on the monitors as last read, reading them now the first time.
fn with_screens<R>(s: &PinState, f: impl FnOnce(&Layout) -> R) -> Option<R> {
    if s.screens.borrow().is_none() {
        s.screens.replace(snip_win::monitors().ok());
    }
    s.screens.borrow().as_ref().map(f)
}

/// The bounds of the monitor at `p` (or the nearest), from the monitors as last read.
fn screen_at(s: &PinState, p: Point) -> Rect {
    with_screens(s, |l| l.nearest(p).bounds).unwrap_or(UNBOUNDED)
}

/// The monitor of `layout` a new pin's view `view` is placed for: the one most of it is on,
/// else the one nearest its middle.
pub(super) fn screen_in(layout: Option<&Layout>, view: Rect) -> Rect {
    layout.map_or(UNBOUNDED, |l| {
        most_of(l, view)
            .unwrap_or_else(|| l.nearest(centre(view)))
            .bounds
    })
}

/// How far the pin's chrome's window reaches past the view each side, in pixels.
fn margin_of(s: &PinState) -> i32 {
    s.follower.get().map_or(0, |(_, margin)| margin)
}

/// The pin's placement, its view moved along should Windows have moved its window by itself
/// (as it can when a monitor goes).
pub(super) fn placed_now(hwnd: HWND, s: &PinState) -> Placed {
    let placed = s.placed.get();
    let now = window_rect(hwnd);
    if now == placed.window || now == Rect::default() {
        return placed;
    }
    let (dx, dy) = (now.left - placed.window.left, now.top - placed.window.top);
    let view = placed.view.translate(dx, dy);
    let screen = with_screens(s, |l| screen_in(Some(l), view)).unwrap_or(placed.screen);
    let moved = Placed {
        view,
        window: placed.window.translate(dx, dy),
        chrome: placed.chrome.translate(dx, dy),
        screen,
        ..placed
    };
    s.placed.set(moved);
    if placed.screen != Rect::default() && moved.screen != placed.screen {
        let mut gate = s.boost_gate.get();
        gate.invalidate_display();
        s.boost_gate.set(gate);
    } else {
        let mut gate = s.boost_gate.get();
        if gate.check_monitor_changed_with(|| s.lookup_monitor(hwnd)) {
            s.boost_gate.set(gate);
        }
    }
    moved
}

/// Moves the pin's view to `view`, shown on `screen` ([`place_view`]): its windows move (and
/// size, when that changes) only when they change, which a zoomed-in pin larger than its
/// monitor does not while its view covers the monitor; the picture's place in them and the
/// chrome's layout follow, committed when they changed. A view that fits moves as before: its
/// windows only, the picture moving with them.
fn move_view(hwnd: HWND, s: &PinState, view: Rect, screen: Rect) {
    move_view_traced(hwnd, s, view, screen, None, None);
}

fn move_view_traced(
    hwnd: HWND,
    s: &PinState,
    view: Rect,
    screen: Rect,
    msg_qpc: Option<i64>,
    trace_kind: Option<PinTraceKind>,
) {
    let was = s.placed.get();
    let placed = place_view(view, screen, margin_of(s), s.zoom.get());
    s.placed.set(placed);
    if was.screen != Rect::default() && placed.screen != was.screen {
        let mut gate = s.boost_gate.get();
        gate.invalidate_display();
        s.boost_gate.set(gate);
    }
    let mut changed = false;
    if placed.offset != was.offset {
        if let Err(e) = s.layer.set_zoom(s.zoom.get(), placed.offset) {
            warn!("pin: cannot move its picture: {e}");
        }
        changed = true;
    }
    if placed.around != was.around {
        if let Some(c) = s.chrome.borrow().as_ref() {
            let _ = c.layer.layout(
                None,
                view.size(),
                placed.around,
                scale_of(hwnd),
                chrome_look(s),
            );
        }
        changed = true;
    }
    let mut place_qpc = None;
    if placed.window != was.window || placed.chrome != was.chrome {
        let resize =
            placed.window.size() != was.window.size() || placed.chrome.size() != was.chrome.size();
        let ps = trace_kind
            .filter(|_| s.trace_on())
            .map(|_| vblank_guard::qpc_now());
        changed |= place(hwnd, s, placed.window, placed.chrome, resize);
        let pe = ps.map(|_| vblank_guard::qpc_now());
        place_qpc = ps.zip(pe);
    } else if s.through.get() {
        // Even when the window stays, the picture or the monitors may have moved.
        changed |= sync_badge(hwnd, s);
    }
    let mut commit_qpc = None;
    if changed {
        let cs = trace_kind
            .filter(|_| s.trace_on())
            .map(|_| vblank_guard::qpc_now());
        s.commit("its view");
        let ce = cs.map(|_| vblank_guard::qpc_now());
        commit_qpc = cs.zip(ce);
    }
    if let Some(kind) = trace_kind
        && s.trace_on()
    {
        s.record_trace(hwnd, kind, msg_qpc, place_qpc, commit_qpc);
    }
}

/// Stops every timer of the window ([`TIMERS`]): a window put away or reused for another
/// pin keeps none of the last one's.
fn kill_timers(hwnd: HWND) {
    for id in TIMERS {
        // SAFETY: our window's timer, on this thread; one not set only makes the call fail.
        let _ = unsafe { KillTimer(Some(hwnd), id) };
    }
}

/// Where `at` (a point in the pin at `before`) is in the pin at `after`, zoomed `ratio` times
/// around `anchor` (on the virtual desktop): the same point of the picture.
fn zoomed_point(at: Point, before: Rect, after: Rect, anchor: Point, ratio: f32) -> Point {
    let map = |p: i32, a: i32| a as f32 + (p - a) as f32 * ratio;
    Point {
        x: map(before.left + at.x, anchor.x).round() as i32 - after.left,
        y: map(before.top + at.y, anchor.y).round() as i32 - after.top,
    }
}

/// Sets the pin's opacity, in percent: with `fade` (and animations on) over
/// [`motion::FASTER_MS`], else at once.
pub(super) fn set_opacity(hwnd: HWND, s: &PinState, percent: u8, fade: bool) {
    let before = s.opacity.get();
    if percent == before {
        return;
    }
    let msg_qpc = s.trace_on().then(vblank_guard::qpc_now);
    s.opacity.set(percent);
    let to = f32::from(percent) / 100.0;
    let shown = if fade && s.animate.get() {
        boost_motion(hwnd, s, BOOST_MS, false);
        s.layer.fade_to(to)
    } else {
        s.layer.set_opacity(to)
    };
    let cs = s.trace_on().then(vblank_guard::qpc_now);
    let res = shown.and_then(|()| s.layer.commit());
    let ce = s.trace_on().then(vblank_guard::qpc_now);
    if let Err(e) = res {
        s.failed("its opacity", &e);
    } else if s.trace_on() {
        s.record_trace(hwnd, PinTraceKind::Opacity, msg_qpc, None, cs.zip(ce));
    }
    s.note(PinEvent::Opacity {
        id: s.id.get(),
        percent,
    });
}

/// Back to 100 % size (about its centre) and full opacity (a middle click).
pub(super) fn reset_view(hwnd: HWND, s: &PinState) {
    s.zoom_held.set(0);
    s.opacity_rest.set(0);
    // The opacity first: the zoom's news comes last, so the label shows "100%".
    set_opacity(hwnd, s, 100, true);
    set_zoom(hwnd, s, 1.0, zoom_centre(hwnd, s));
}

/// Shrinking towards an off-screen centre can take the last visible part of a pin
/// with it. In that case zoom around the middle of the part still in reach.
pub(super) fn zoom_centre(hwnd: HWND, s: &PinState) -> Point {
    let r = window_rect(hwnd);
    let middle = centre(r);
    with_screens(s, |layout| {
        if layout.monitor_at(middle).is_some() {
            return middle;
        }
        most_of(layout, r)
            .and_then(|m| r.intersect(&m.bounds))
            .map_or(middle, |part| Point {
                x: part.left + part.width() as i32 / 2,
                y: part.top + part.height() as i32 / 2,
            })
    })
    .unwrap_or(middle)
}

/// The middle of `r`.
pub(super) fn centre(r: Rect) -> Point {
    Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    }
}

/// The virtual desktop can include gaps. Keep a grip on a real monitor at its
/// scale, but let even a tiny pin straddle a shared edge without sticking.
fn clamp_move(layout: &Layout, r: Rect, monitor: &Monitor) -> Rect {
    let keep = dip_to_px(PIN_GRAB_DIP as f32, monitor.scale_percent);
    let clamped = pin_clamp_drag(r, monitor.bounds, keep);
    if clamped != r
        && layout
            .monitors()
            .iter()
            .any(|m| m.id != monitor.id && m.bounds.intersect(&r).is_some())
    {
        pin_clamp_drag(r, layout.virtual_bounds(), keep)
    } else {
        clamped
    }
}

/// Moves the pin `dx`, `dy` pixels (the arrow keys), keeping a part to grab on the desktop,
/// its chrome with it.
fn nudge(hwnd: HWND, s: &PinState, dx: i32, dy: i32) {
    let placed = placed_now(hwnd, s);
    let r = placed.view;
    let wanted = r.translate(dx, dy);
    let Some((to, screen)) = with_screens(s, |layout| {
        let monitor = most_of(layout, wanted).unwrap_or_else(|| layout.nearest(centre(r)));
        (clamp_move(layout, wanted, monitor), monitor.bounds)
    }) else {
        return;
    };
    if to == r {
        return;
    }
    let msg_qpc = s.trace_on().then(vblank_guard::qpc_now);
    move_view_traced(hwnd, s, to, screen, msg_qpc, Some(PinTraceKind::Nudge));
    s.note(PinEvent::Moved {
        id: s.id.get(),
        rect: s.placed.get().window,
    });
}

/// The pin lets the mouse through to the windows under it (`on`), or takes it again: its
/// window's style changes (layered and transparent: Windows skips it for every mouse
/// message), its hover chrome goes, and its badge shows the state. While it lets the mouse
/// through, its badge still takes it: a click there takes it again ([`sync_badge`]).
pub(super) fn click_through(hwnd: HWND, s: &PinState, on: bool) {
    if s.closing.get() || s.through.replace(on) == on {
        return;
    }
    // A hidden pin stays out of the mouse's way until it shows again.
    set_click_through(hwnd, on || s.hidden.get());
    s.badge_hot.set(false);
    s.badge_down.set(false);
    // SAFETY: our window's timer, on this thread; one not set only makes the call fail.
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_TIP) };
    hide_hint(s);
    sync_badge(hwnd, s);
    if on {
        cancel_hint(hwnd, s, true);
        cancel_drag(s);
        // SAFETY: releasing the mouse is harmless when this window does not hold it.
        let _ = unsafe { ReleaseCapture() };
        s.button_hot.set(false);
        s.button_down.set(false);
        if s.hovered.replace(false) {
            s.note(PinEvent::HoverLeave(s.id.get()));
        }
    }
    if let Some(c) = s.chrome.borrow().as_ref()
        && let Err(e) = c.layer.click_through(on)
    {
        warn!("pin: cannot show its click-through: {e}");
    }
    sync_chrome(s);
    s.commit("its click-through");
    s.note(PinEvent::ClickThrough { id: s.id.get(), on });
}

/// Keep the usual corner, even across a monitor boundary. If the badge would be
/// cut off, put it on the visible chrome of the monitor showing most of the pin.
/// A zoomed view cut to one monitor already has its chrome cut to it as well.
fn badge_target(placed: &Placed, screens: Option<&Layout>, corner: Rect) -> Rect {
    if placed.around.is_some() {
        return corner.clamp_to(&placed.chrome);
    }
    let screen = if let Some(layout) = screens {
        // Layout excludes overlaps, so shared edges count once and gaps never count.
        let area = |r: Rect| u64::from(r.width()) * u64::from(r.height());
        let shown: u64 = layout
            .monitors()
            .iter()
            .filter_map(|m| m.bounds.intersect(&corner))
            .map(area)
            .sum();
        if shown == area(corner) {
            return corner;
        }
        most_of(layout, placed.window).map_or(placed.screen, |m| m.bounds)
    } else {
        placed.screen
    };
    let room = placed.chrome.intersect(&screen).unwrap_or(placed.chrome);
    corner.clamp_to(&room)
}

/// Puts the window over a click-through pin's badge (made the first time) where the badge
/// is, directly above the chrome, shown while the pin shows; hides it otherwise. It is the
/// one part of such a pin that takes the mouse: a plain window, not layered or transparent
/// and with nothing to show, so Windows hit-tests it by its rect, over any program's
/// windows. (The chrome's own window cannot be that part: it spans the pin and its
/// shadow, and `HTTRANSPARENT` passes the mouse on only to windows of its own thread.)
/// Returns whether its art moved and needs a commit.
pub(super) fn sync_badge(hwnd: HWND, s: &PinState) -> bool {
    let chrome = s.chrome.borrow();
    let Some(c) = chrome.as_ref() else {
        return false;
    };
    let want = s.through.get() && !s.closing.get() && !s.hidden.get() && !s.covered.get();
    let badge = match c.badge.get() {
        Some(b) => b,
        None if want => match create_badge_window(c.hwnd, hwnd) {
            Ok(b) => {
                c.badge.set(Some(b));
                b
            }
            Err(e) => {
                warn!("pin: cannot make its badge's window: {e}");
                return false;
            }
        },
        None => return false,
    };
    // SAFETY: plain queries of our windows.
    let (shown, pin_shown) = unsafe {
        (
            IsWindowVisible(badge).as_bool(),
            IsWindowVisible(hwnd).as_bool(),
        )
    };
    if !want {
        if shown {
            // SAFETY: our window, on this thread.
            let _ = unsafe { ShowWindow(badge, SW_HIDE) };
        }
        return false;
    }
    let placed = s.placed.get();
    let corner =
        pin_badge(scale_of(hwnd), c.layer.small()).translate(placed.view.left, placed.view.top);
    let r = badge_target(&placed, s.screens.borrow().as_ref(), corner);
    let moved = c
        .layer
        .shift_badge(Point {
            x: r.left - corner.left,
            y: r.top - corner.top,
        })
        .unwrap_or_else(|e| {
            s.failed("its badge", &e);
            false
        });
    // Directly above the chrome (the window above it goes first), unless it is already.
    // SAFETY: a plain query; none above gives an error.
    let above = unsafe { GetWindow(c.hwnd, GW_HWNDPREV) }
        .ok()
        .filter(|h| !h.is_invalid());
    let (after, z) = match above {
        Some(h) if h == badge => (None, SWP_NOZORDER),
        Some(h) => (Some(h), SWP_NOOWNERZORDER),
        None => (Some(HWND_TOP), SWP_NOOWNERZORDER),
    };
    let visibility = if pin_shown {
        SWP_SHOWWINDOW
    } else {
        SWP_HIDEWINDOW
    };
    // SAFETY: our window; plain values.
    let _ = unsafe {
        SetWindowPos(
            badge,
            after,
            r.left,
            r.top,
            r.width() as i32,
            r.height() as i32,
            SWP_NOACTIVATE | z | visibility,
        )
    };
    moved
}

/// The window over the badge of the pin whose chrome is `c`, once made ([`sync_badge`]).
pub(super) fn badge_of(c: &ChromeWindow) -> Option<HWND> {
    c.badge.get()
}

/// The window over a click-through pin's badge ([`sync_badge`]), owned by its chrome
/// `chrome` (so above it), handing its mouse to the pin's window `pin`; hidden.
fn create_badge_window(chrome: HWND, pin: HWND) -> Result<HWND, WinError> {
    // SAFETY: no module name: the handle of this program, which is never freed.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::new("pin: GetModuleHandleW", e.code().0))?;
    let instance = HINSTANCE::from(module);
    // SAFETY: a system cursor; no module.
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(badge_wndproc),
        hInstance: instance,
        hCursor: cursor,
        lpszClassName: BADGE_CLASS,
        ..Default::default()
    };
    // SAFETY: `wc` is complete and its strings are static.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let e = windows::core::Error::from_thread();
        if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(WinError::new("pin: RegisterClassExW (badge)", e.code().0));
        }
    }
    // SAFETY: the class is registered; its strings are static; a popup's parent is its
    // owner.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE,
            BADGE_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            Some(chrome),
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|e| WinError::new("pin: CreateWindowExW (badge)", e.code().0))?;
    // SAFETY: our window, on this thread; the pin's window outlives it (its chrome, which
    // owns this one, goes with the pin's state).
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, pin.0 as isize) };
    Ok(hwnd)
}

/// The badge window's procedure: it takes the mouse over its whole rect, is never
/// activated, and hands its mouse messages to the pin's window ([`badge_input`]).
extern "system" fn badge_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCCALCSIZE => LRESULT(0),
        WM_MOUSEMOVE | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP
        | WM_CAPTURECHANGED => {
            // SAFETY: a plain read of our window's slot: the pin's window, or none.
            let pin = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if pin != 0 {
                // SAFETY: the pin's window, on this thread: a direct call.
                unsafe {
                    SendMessageW(
                        HWND(pin as *mut core::ffi::c_void),
                        WM_BADGE,
                        Some(WPARAM(msg as usize)),
                        Some(lp),
                    )
                };
            }
            LRESULT(0)
        }
        // SAFETY: the default handling of our own window's message.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// The badge's window of the click-through pin of `hwnd` had the mouse message `msg` (with
/// `lp`, in its own client area): resting there shows the tooltip
/// [`snip_render::PIN_THROUGH_TIP`] ([`TIMER_TIP`], [`PinEvent::ThroughTip`]); a click
/// there takes the mouse again, the badge landing as it changes back.
fn badge_input(hwnd: HWND, s: &PinState, msg: u32, lp: LPARAM) {
    let badge = s.chrome.borrow().as_ref().and_then(|c| c.badge.get());
    let Some(badge) = badge.filter(|_| s.through.get() && !s.closing.get()) else {
        return;
    };
    match msg {
        WM_MOUSEMOVE => {
            // Where the tooltip goes, in the pin's window.
            let (b, w, p) = (window_rect(badge), window_rect(hwnd), client_point(lp));
            s.pointer.set(Point {
                x: b.left - w.left + p.x,
                y: b.top - w.top + p.y,
            });
            if !s.badge_hot.replace(true) {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: badge,
                    dwHoverTime: 0,
                };
                // SAFETY: `tme` is a live local, filled in; our window, on this thread; no
                // callback, so WM_TIMER is posted to it.
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                    SetTimer(Some(hwnd), TIMER_TIP, HINT_REST_MS, None);
                }
            }
        }
        WM_MOUSELEAVE => {
            s.badge_hot.set(false);
            // SAFETY: our window's timer, on this thread.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_TIP) };
            hide_hint(s);
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            s.badge_down.set(true);
            // SAFETY: our windows, on this thread.
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_TIP);
                SetCapture(badge);
            }
            hide_hint(s);
        }
        WM_LBUTTONUP if s.badge_down.replace(false) => {
            // SAFETY: releasing the mouse is harmless when this window does not hold it.
            let _ = unsafe { ReleaseCapture() };
            let r = window_rect(badge);
            let p = client_point(lp);
            if p.x >= 0 && p.y >= 0 && p.x < r.width() as i32 && p.y < r.height() as i32 {
                click_through(hwnd, s, false);
            }
        }
        WM_CAPTURECHANGED => s.badge_down.set(false),
        _ => {}
    }
}

/// After a display change: moves the pin onto the nearest monitor, at once, if too little
/// of it is left on any. True when it moved.
pub(super) fn keep_on_screen(hwnd: HWND, s: &PinState) -> bool {
    snip_win::invalidate_monitors_cache();
    let Ok(layout) = snip_win::monitors() else {
        return false;
    };
    let monitors: Vec<(Rect, u32)> = layout
        .monitors()
        .iter()
        .map(|m| (m.bounds, m.scale_percent))
        .collect();
    let placed = placed_now(hwnd, s);
    let to = pin_keep_on_screen(placed.view, &monitors);
    let view = to.unwrap_or(placed.view);
    // Its monitor stays its own while it is there; else the one most of it is on now.
    let screen = if monitors.iter().any(|(b, _)| *b == placed.screen) {
        placed.screen
    } else {
        let window = placed
            .window
            .translate(view.left - placed.view.left, view.top - placed.view.top);
        most_of(&layout, window)
            .unwrap_or_else(|| layout.nearest(centre(view)))
            .bounds
    };
    s.screens.replace(Some(layout));
    // Cut to a monitor that changed, a view that stays may still need its windows anew.
    move_view(hwnd, s, view, screen);
    if to.is_none() {
        return false;
    }
    s.note(PinEvent::Moved {
        id: s.id.get(),
        rect: s.placed.get().window,
    });
    true
}

/// The window procedure.
extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(lp) = crate::ime::focus(hwnd, msg, wp, lp) else {
        return LRESULT(0);
    };
    // SAFETY: GWLP_USERDATA holds the pointer `PinWindow::new` stored, alive until
    // WM_NCDESTROY takes it back; zero before.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const PinState;
    forget_look(msg);
    if msg == WM_NCDESTROY {
        if !raw.is_null() {
            // SAFETY: the pointer from `Rc::into_raw`, alive until taken back just below.
            let s = unsafe { &*raw };
            destroyed(s);
            // SAFETY: the pointer from `Rc::into_raw`, taken back once.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(raw));
            }
        }
        // SAFETY: the default handling of our own window's message.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    if raw.is_null() {
        // SAFETY: as above.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: alive until WM_NCDESTROY (above); a count is taken for this call, as the
    // procedure may be re-entered by the calls it makes.
    let s = unsafe {
        Rc::increment_strong_count(raw);
        Rc::from_raw(raw)
    };
    if msg == WM_SETTINGCHANGE {
        animations_changed(&s, snip_win::animations_enabled());
    }
    match handle(hwnd, &s, msg, wp, lp) {
        Some(r) => r,
        // SAFETY: as above.
        None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Windows' "Animation effects" is `on` (read again when a setting changed): turned off,
/// the pin's fades and its badge's landing are at their end from the next commit; turned
/// on, nothing replays.
fn animations_changed(s: &PinState, on: bool) {
    if s.animate.replace(on) == on {
        return;
    }
    let chrome = s.chrome.borrow();
    let settled = (if on { Ok(()) } else { s.layer.settle() })
        .and_then(|()| chrome.as_ref().map_or(Ok(()), |c| c.layer.set_animate(on)));
    if let Err(e) = settled.and_then(|()| s.layer.commit()) {
        s.failed("its animation setting", &e);
    }
}

/// The window is destroyed. Only its [`PinWindow`]'s drop destroys it; should anything
/// else, the pin is gone at once (the manager hears it, and never reuses the window).
fn destroyed(s: &PinState) {
    s.drag_boost.take();
    s.motion_boost.take();
    s.boost_extended.set(false);
    s.destroyed.set(true);
    if s.dropping.get() {
        return;
    }
    let id = s.id.get();
    warn!(id = id.0, "pin: its window was destroyed");
    if id.0 != 0 {
        if !s.closing.replace(true) {
            s.note(PinEvent::Closing(id));
        }
        // Even mid-fade: its timer died with it. A pin already settled ignores it.
        s.notes.borrow_mut().push_back(Note::Gone(id));
    }
}

/// A message's own handling; `None` for the default.
fn handle(hwnd: HWND, s: &PinState, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if snip_win::invalidate_monitors_if_changed(msg, wp.0) {
        s.screens.replace(None);
        let mut gate = s.boost_gate.get();
        gate.invalidate_display();
        s.boost_gate.set(gate);
    }
    let id = s.id.get();
    if is_close_request(msg, wp) {
        // The spare (no pin yet) and a closing pin have nothing to close.
        if id.0 != 0 {
            start_close(hwnd, s);
        }
        return Some(LRESULT(0));
    }
    match msg {
        // The client area is the whole window.
        WM_NCCALCSIZE => Some(LRESULT(0)),
        WM_NCHITTEST => Some(LRESULT(if s.closing.get() || s.hidden.get() {
            HTTRANSPARENT as isize
        } else {
            HTCLIENT as isize
        })),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if !s.closing.get() && s.button_hot.get() => {
            // The close button takes the press; it closes the pin when let go over it.
            cancel_hint(hwnd, s, true);
            s.button_down.set(true);
            // SAFETY: our window, on this thread.
            unsafe { SetCapture(hwnd) };
            sync_chrome(s);
            s.commit("its chrome");
            Some(LRESULT(0))
        }
        WM_LBUTTONUP if s.button_down.get() => {
            s.button_down.set(false);
            // SAFETY: releasing the mouse is harmless when this window does not hold it.
            let _ = unsafe { ReleaseCapture() };
            let over = close_button(hwnd, s).is_some_and(|b| b.contains(client_point(lp)));
            if over {
                start_close(hwnd, s);
            } else {
                sync_chrome(s);
                s.commit("its chrome");
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONDOWN if !s.closing.get() => {
            cancel_hint(hwnd, s, true);
            let press = client_point(lp);
            // What the drag needs, worked out once rather than at every move; the monitors
            // kept for the moves to find the pointer's.
            let layout = snip_win::monitors().ok();
            let desktop = layout
                .as_ref()
                .map_or_else(|| window_rect(hwnd), |l| l.virtual_bounds());
            if layout.is_some() {
                s.screens.replace(layout);
            }
            let offset = placed_now(hwnd, s).offset;
            // SAFETY: our window.
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            let scale = (dpi * 100 + 48) / 96;
            s.grab.set(Some(Drag {
                at: Point {
                    x: press.x - offset.x,
                    y: press.y - offset.y,
                },
                desktop,
                keep: dip_to_px(PIN_GRAB_DIP as f32, scale),
                slop: dip_to_px(DRAG_SLOP_DIP, scale).max(1),
                lifted: false,
                out: wp.0 & MK_CONTROL != 0,
            }));
            // SAFETY: our window, on this thread.
            unsafe { SetCapture(hwnd) };
            Some(LRESULT(0))
        }
        WM_MOUSEMOVE => {
            // Every move with no leave asked for asks for one, hovered or not: this window
            // has the pointer now, so Windows tracks it here.
            if !s.tracked.get() && !s.closing.get() {
                track_leave(hwnd, s);
            }
            if !s.hovered.get() && !s.closing.get() {
                let msg_qpc = s.trace_on().then(vblank_guard::qpc_now);
                s.hovered.set(true);
                s.note(PinEvent::HoverEnter(id));
                if s.animate.get() {
                    boost_motion(hwnd, s, BOOST_MS, false);
                }
                sync_chrome(s);
                let cs = s.trace_on().then(vblank_guard::qpc_now);
                s.commit("its chrome");
                let ce = s.trace_on().then(vblank_guard::qpc_now);
                if s.trace_on() {
                    s.record_trace(hwnd, PinTraceKind::Hover, msg_qpc, None, cs.zip(ce));
                }
            }
            if let Some(drag) = s.grab.get() {
                drag_to(hwnd, s, drag, client_point(lp));
            } else if !s.button_down.get() {
                track_button(hwnd, s, Some(client_point(lp)));
                rest_hint(hwnd, s, client_point(lp));
            }
            Some(LRESULT(0))
        }
        WM_LBUTTONUP => {
            end_drag(hwnd, s);
            // SAFETY: releasing the mouse is harmless when this window does not hold it.
            let _ = unsafe { ReleaseCapture() };
            Some(LRESULT(0))
        }
        WM_CAPTURECHANGED => {
            end_drag(hwnd, s);
            if s.button_down.replace(false) {
                sync_chrome(s);
                s.commit("its chrome");
            }
            Some(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            s.tracked.set(false);
            leave(hwnd, s);
            Some(LRESULT(0))
        }
        WM_LBUTTONDBLCLK => {
            start_close(hwnd, s);
            Some(LRESULT(0))
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL if !s.closing.get() && !s.hidden.get() => {
            // Every unit counts: a smooth wheel or a touchpad moves less than a notch. The
            // thumb wheel's right and Shift+wheel's up make the pin more opaque; Ctrl+wheel
            // (a touchpad pinch comes as that) zooms; the wheel alone does nothing.
            let delta = i32::from((wp.0 >> 16) as u16 as i16);
            if msg == WM_MOUSEHWHEEL || wp.0 & MK_SHIFT != 0 {
                let (percent, rest) =
                    pin_opacity_wheel(s.opacity.get(), delta, s.opacity_rest.get());
                s.opacity_rest.set(rest);
                if percent == s.opacity.get() {
                    // Held at 20 % or 100 % (or short of a percent): the label shows it.
                    s.note(PinEvent::Opacity {
                        id: s.id.get(),
                        percent,
                    });
                } else {
                    set_opacity(hwnd, s, percent, false);
                }
            } else if wp.0 & MK_CONTROL != 0 {
                wheel_zoom(hwnd, s, delta, screen_point(lp));
            }
            Some(LRESULT(0))
        }
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK if !s.closing.get() => {
            cancel_hint(hwnd, s, true);
            reset_view(hwnd, s);
            Some(LRESULT(0))
        }
        WM_CONTEXTMENU if !s.closing.get() && !s.hidden.get() => {
            // From the keyboard (Shift+F10, the menu key) the point is (-1, -1): the menu
            // opens near the pin's top-left corner.
            let at = screen_point(lp);
            let at = if at.x == -1 && at.y == -1 {
                let r = window_rect(hwnd);
                Point {
                    x: r.left + 12,
                    y: r.top + 12,
                }
            } else {
                at
            };
            s.note(PinEvent::ContextMenu { id, at });
            Some(LRESULT(0))
        }
        // A hidden pin that kept the focus takes no key.
        WM_KEYDOWN if s.hidden.get() => Some(LRESULT(0)),
        WM_KEYDOWN if !s.closing.get() => {
            let vk = wp.0 as u16;
            let step = if key_down(VK_SHIFT.0) {
                NUDGE_PX.1
            } else {
                NUDGE_PX.0
            };
            let arrow = match vk {
                v if v == VK_LEFT.0 => Some((-step, 0)),
                v if v == VK_RIGHT.0 => Some((step, 0)),
                v if v == VK_UP.0 => Some((0, -step)),
                v if v == VK_DOWN.0 => Some((0, step)),
                _ => None,
            };
            if wp.0 == usize::from(VK_ESCAPE.0) {
                start_close(hwnd, s);
            } else if let Some((dx, dy)) = arrow.filter(|_| !key_down(VK_CONTROL.0)) {
                nudge(hwnd, s, dx, dy);
            } else {
                s.note(PinEvent::Key {
                    id,
                    vk: wp.0 as u16,
                    ctrl: key_down(VK_CONTROL.0),
                    shift: key_down(VK_SHIFT.0),
                });
            }
            Some(LRESULT(0))
        }
        WM_SETFOCUS => {
            s.focused.set(true);
            sync_chrome(s);
            s.commit("its chrome");
            s.note(PinEvent::Focus { id, focused: true });
            Some(LRESULT(0))
        }
        WM_KILLFOCUS => {
            s.focused.set(false);
            sync_chrome(s);
            s.commit("its chrome");
            s.note(PinEvent::Focus { id, focused: false });
            Some(LRESULT(0))
        }
        // The picture's pixels are the truth: a pin keeps its size in physical pixels on a
        // monitor of another scale (the suggested rect is not taken); only the chrome
        // follows the new scale.
        // The spare window (no pin, or a closed one) only takes the default handling.
        WM_DPICHANGED | WM_DISPLAYCHANGE if s.closing.get() || id.0 == 0 => None,
        WM_DPICHANGED => {
            let mut gate = s.boost_gate.get();
            gate.invalidate_display();
            s.boost_gate.set(gate);
            let dpi = u32::from((wp.0 & 0xffff) as u16);
            s.note(PinEvent::DpiChanged {
                id,
                scale_percent: (dpi * 100 + 48) / 96,
            });
            Some(LRESULT(0))
        }
        WM_DISPLAYCHANGE => {
            let mut gate = s.boost_gate.get();
            gate.invalidate_display();
            s.boost_gate.set(gate);
            keep_on_screen(hwnd, s);
            None
        }
        WM_TIMER if wp.0 == TIMER_HINT => {
            // SAFETY: our window's timer, on this thread.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_HINT) };
            if s.hovered.get()
                && s.grab.get().is_none()
                && !s.button_down.get()
                && !s.closing.get()
                && s.hints_left.get() > 0
            {
                s.note(PinEvent::Hint {
                    id,
                    at: s.pointer.get(),
                });
            }
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_TIP => {
            // SAFETY: our window's timer, on this thread.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_TIP) };
            if s.badge_hot.get() && !s.badge_down.get() && s.through.get() && !s.closing.get() {
                s.note(PinEvent::ThroughTip {
                    id,
                    at: s.pointer.get(),
                });
            }
            Some(LRESULT(0))
        }
        WM_BADGE => {
            badge_input(hwnd, s, wp.0 as u32, lp);
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_HIDDEN => {
            // SAFETY: our window's timer, on this thread.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_HIDDEN) };
            if s.hidden.get() && !s.closing.get() {
                hide_windows(hwnd, s);
            }
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_COVER => {
            // SAFETY: our window's timer, on this thread.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_COVER) };
            let settled = s.chrome.borrow().as_ref().map(|c| c.layer.settle_cover());
            commit_cover(hwnd, s, settled);
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_SETTLE => {
            let under = under_pointer(hwnd, s, cursor_pos());
            settle_hover(hwnd, s, under);
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_LANDED => {
            let under = under_pointer(hwnd, s, cursor_pos());
            landed(hwnd, s, under);
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_CLOSED => {
            // SAFETY: our window's timer, on this thread.
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_CLOSED) };
            hide_windows(hwnd, s);
            s.notes.borrow_mut().push_back(Note::Gone(id));
            Some(LRESULT(0))
        }
        WM_TIMER if wp.0 == TIMER_BOOST => {
            if !s.boost_extended.replace(false) {
                drop_motion_boost(hwnd, s);
            }
            Some(LRESULT(0))
        }
        _ => None,
    }
}

/// Asks Windows for a `WM_MOUSELEAVE` once the pointer leaves the window (at once, when it
/// is not the window under the pointer).
fn track_leave(hwnd: HWND, s: &PinState) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: `tme` is a live local, filled in.
    s.tracked.set(unsafe { TrackMouseEvent(&mut tme) }.is_ok());
}

/// The pointer has left the pin: a hint goes, and a hovered pin's glow, button and lift
/// fade out as they leave.
fn leave(hwnd: HWND, s: &PinState) {
    cancel_hint(hwnd, s, true);
    s.button_hot.set(false);
    if s.hovered.replace(false) {
        let msg_qpc = s.trace_on().then(vblank_guard::qpc_now);
        s.note(PinEvent::HoverLeave(s.id.get()));
        if s.animate.get() {
            boost_motion(hwnd, s, BOOST_MS, false);
        }
        sync_chrome(s);
        let cs = s.trace_on().then(vblank_guard::qpc_now);
        s.commit("its chrome");
        let ce = s.trace_on().then(vblank_guard::qpc_now);
        if s.trace_on() {
            s.record_trace(hwnd, PinTraceKind::Hover, msg_qpc, None, cs.zip(ce));
            s.flush_trace();
        }
    }
}

/// Something came between the pointer, now at `pointer` (on the virtual desktop; `None`
/// when it cannot be read), and the pin: a capture's overlay, whose windows took the
/// mouse. A press or drag cannot have outlived it: it ends, put down. Whatever leave
/// Windows tracked is forgotten. A hover still on is judged by the window really under the
/// pointer, not the pin's rect (an overlay's window may still be over it): elsewhere, it
/// ends now as a leave does; over the pin, it is checked again until settled
/// ([`settle_hover`]), as the move Windows sends when the overlay's windows go usually
/// asks for the leave first.
pub(super) fn regain_pointer(hwnd: HWND, s: &PinState, pointer: Option<Point>) {
    if s.grab.get().is_some() || s.button_down.get() || s.badge_down.get() {
        // SAFETY: plain query; our window only gives up a capture it holds.
        if unsafe { GetCapture() } == hwnd {
            // SAFETY: releasing the mouse is harmless when this window does not hold it.
            let _ = unsafe { ReleaseCapture() };
        }
        end_drag(hwnd, s);
        s.badge_down.set(false);
        if s.button_down.replace(false) {
            sync_chrome(s);
            s.commit("its chrome");
        }
    }
    s.tracked.set(false);
    stop_settle(hwnd, s);
    if !s.hovered.get() || s.closing.get() {
        return;
    }
    let under = under_pointer(hwnd, s, pointer);
    match hover_verdict(true, s.covered.get(), false, under) {
        Settle::Leave => leave(hwnd, s),
        Settle::Arm => start_settle(hwnd, s),
        Settle::Done => {}
    }
}

/// What is under the pointer, for [`hover_verdict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Under {
    /// One of the pin's windows: its own, its chrome's or its badge's.
    Pin,
    /// Any other window (another program's, an overlay's still shown, another pin), or none.
    Other,
    /// The pointer cannot be read (as on the secure desktop).
    Unknown,
}

/// What the hover's check after a give-back does ([`hover_verdict`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Settle {
    /// Nothing more: not hovered, covered again (the next give-back checks), or hovered
    /// with its leave asked for from the window that has the pointer.
    Done,
    /// The pointer is not over the pin: the hover ends as a leave does.
    Leave,
    /// Over the pin with no leave asked for since the give-back: one is asked for, and the
    /// check looks again ([`TIMER_SETTLE`]). Windows posts the leave at once if the pin was
    /// not the window under the pointer after all; it comes before the next look.
    Arm,
}

/// The hover's check after a give-back: a pin `hovered` (and not closing), `covered` by a
/// capture's overlay again or not, with a leave asked for since the give-back (`tracked`),
/// and `under` the pointer.
pub(super) fn hover_verdict(hovered: bool, covered: bool, tracked: bool, under: Under) -> Settle {
    if !hovered || covered {
        return Settle::Done;
    }
    match under {
        Under::Pin if tracked => Settle::Done,
        Under::Pin => Settle::Arm,
        Under::Other | Under::Unknown => Settle::Leave,
    }
}

/// The window under `pointer` (on the virtual desktop), as Windows hit-tests it for the
/// mouse: the pin's own windows, or another.
fn under_pointer(hwnd: HWND, s: &PinState, pointer: Option<Point>) -> Under {
    let Some(p) = pointer else {
        return Under::Unknown;
    };
    // SAFETY: a plain query; it may ask our own windows on this thread where the point is.
    let at = unsafe { WindowFromPoint(POINT { x: p.x, y: p.y }) };
    let chrome = s.chrome.borrow();
    let ours = !at.is_invalid()
        && (at == hwnd
            || chrome
                .as_ref()
                .is_some_and(|c| at == c.hwnd || c.badge.get() == Some(at)));
    if ours { Under::Pin } else { Under::Other }
}

/// The pointer on the virtual desktop now; `None` when it cannot be read.
fn cursor_pos() -> Option<Point> {
    let mut at = POINT::default();
    // SAFETY: `at` is a live local.
    unsafe { GetCursorPos(&mut at) }
        .is_ok()
        .then_some(Point { x: at.x, y: at.y })
}

/// Starts the hover's check after a give-back ([`TIMER_SETTLE`]); without a timer, the
/// leave is asked for at once instead.
pub(super) fn start_settle(hwnd: HWND, s: &PinState) {
    // SAFETY: our window, on this thread; no callback, so WM_TIMER is posted to it. Set
    // again, it is replaced.
    if unsafe { SetTimer(Some(hwnd), TIMER_SETTLE, SETTLE_MS, None) } != 0 {
        s.settle_ticks.set(SETTLE_TICKS);
    } else {
        s.settle_ticks.set(0);
        track_leave(hwnd, s);
    }
}

/// Stops the hover's check after a give-back, if it runs.
fn stop_settle(hwnd: HWND, s: &PinState) {
    if s.settle_ticks.replace(0) != 0 {
        // SAFETY: our window's timer, on this thread.
        let _ = unsafe { KillTimer(Some(hwnd), TIMER_SETTLE) };
    }
}

/// One look of the hover's check after a give-back, with `under` under the pointer
/// ([`hover_verdict`]): a hover with the pointer elsewhere ends as a leave does (its glow,
/// button and lift fade out), one over the pin gets its leave asked for. The check stops
/// once settled, or after [`SETTLE_TICKS`] looks at the latest. True once it has stopped.
pub(super) fn settle_hover(hwnd: HWND, s: &PinState, under: Under) -> bool {
    let tracked = s.tracked.get();
    let verdict = hover_verdict(
        s.hovered.get() && !s.closing.get(),
        s.covered.get(),
        tracked,
        under,
    );
    match verdict {
        Settle::Leave => leave(hwnd, s),
        Settle::Arm => track_leave(hwnd, s),
        Settle::Done => {}
    }
    let left = s.settle_ticks.get().saturating_sub(1);
    let stopped = verdict != Settle::Arm || left == 0;
    if stopped {
        stop_settle(hwnd, s);
    } else {
        s.settle_ticks.set(left);
    }
    stopped
}

/// A new pin has just shown: it is looked at once more when it has landed ([`landed`], at
/// [`TIMER_LANDED`]).
pub(super) fn made(hwnd: HWND) {
    // SAFETY: our window, on this thread; no callback, so WM_TIMER is posted to it. Set
    // again, it is replaced.
    unsafe { SetTimer(Some(hwnd), TIMER_LANDED, LANDED_MS, None) };
}

/// A new pin has landed, with `under` under the pointer: the one look at it after it showed
/// ([`LANDED_MS`]). A pin shows under a still pointer, often over the closing overlay it
/// was made from, and hears of the pointer only through the moves Windows sends as windows
/// come and go: a hover that began so is judged as after a give-back ([`hover_verdict`]),
/// ended with the pointer elsewhere and its leave asked for if it is not, so the pin is
/// never left looking hovered. A press or drag under way, or that check already running, is
/// left alone.
pub(super) fn landed(hwnd: HWND, s: &PinState, under: Under) {
    // SAFETY: our window's timer, on this thread; one not set only makes the call fail.
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_LANDED) };
    if s.closing.get() {
        return;
    }
    let tracked = s.tracked.get();
    let held = s.grab.get().is_some() || s.button_down.get() || s.badge_down.get();
    let verdict = if held || s.settle_ticks.get() != 0 {
        Settle::Done
    } else {
        hover_verdict(s.hovered.get(), s.covered.get(), tracked, under)
    };
    match verdict {
        Settle::Leave => leave(hwnd, s),
        Settle::Arm => track_leave(hwnd, s),
        Settle::Done => {}
    }
}

/// Drops any active drag state (clock boost, grab, lifted shadow and cursor), returning
/// `true` when a drag was held so callers that release capture conditionally can do so.
fn cancel_drag(s: &PinState) -> bool {
    s.drag_boost.take();
    let Some(drag) = s.grab.take() else {
        return false;
    };
    if drag.lifted {
        set_cursor(IDC_ARROW);
        lift(s, false);
    }
    true
}

/// The drag ends; the place it ended at is news, and a pin picked up is put down: its
/// shadow settles and the arrow comes back.
fn end_drag(hwnd: HWND, s: &PinState) {
    s.drag_boost.take();
    let Some(drag) = s.grab.take() else { return };
    if s.closing.get() {
        return;
    }
    if drag.lifted {
        set_cursor(IDC_ARROW);
        lift(s, false);
    }
    let mut gate = s.boost_gate.get();
    if gate.check_monitor_changed_with(|| s.lookup_monitor(hwnd)) || !gate.has_baseline() {
        gate.ensure_nominal_with(
            || s.lookup_monitor(hwnd),
            |m| (s.lookup_monitor_hz(hwnd), s.lookup_target_key(m)),
        );
        let key = gate.target_key();
        gate.seed_baseline(compositor_stats::detailed_counts_for_target(key));
    }
    s.boost_gate.set(gate);
    let msg_qpc = s.trace_on().then(vblank_guard::qpc_now);
    sync_chrome(s);
    let cs = s.trace_on().then(vblank_guard::qpc_now);
    s.commit("its drop");
    let ce = s.trace_on().then(vblank_guard::qpc_now);
    if s.trace_on() {
        s.record_trace(hwnd, PinTraceKind::DragDrop, msg_qpc, None, cs.zip(ce));
        s.flush_trace();
    }
    s.note(PinEvent::Moved {
        id: s.id.get(),
        rect: window_rect(hwnd),
    });
}

/// The pin is picked up (`up`) or put down: its chrome's shadow deepens or settles, from
/// the next commit.
fn lift(s: &PinState, up: bool) {
    if let Some(c) = s.chrome.borrow().as_ref()
        && let Err(e) = c.layer.lifted(up)
    {
        warn!("pin: cannot lift its shadow: {e}");
    }
}

/// Shows the system pointer `cursor` now.
fn set_cursor(cursor: windows::core::PCWSTR) {
    // SAFETY: a system cursor; no module.
    if let Ok(c) = unsafe { LoadCursorW(None, cursor) } {
        // SAFETY: a plain call with a system cursor.
        unsafe { SetCursor(Some(c)) };
    }
}

/// The pointer moved to `client` over the pin, with no button down: a hint showing goes,
/// and while hints are left, one may show once the pointer rests ([`TIMER_HINT`]). A
/// message that did not move it changes nothing.
fn rest_hint(hwnd: HWND, s: &PinState, client: Point) {
    if s.pointer.replace(client) == client && s.hint_up.get() {
        return;
    }
    hide_hint(s);
    if s.hints_left.get() > 0 && !s.closing.get() {
        // SAFETY: our window, on this thread; no callback, so WM_TIMER is posted to it. A
        // timer of the same id is replaced: the rest starts again.
        unsafe { SetTimer(Some(hwnd), TIMER_HINT, HINT_REST_MS, None) };
    }
}

/// No hint now: its rest is cancelled and, with `fade`, one showing fades out (else the
/// chrome hides it with the rest).
fn cancel_hint(hwnd: HWND, s: &PinState, fade: bool) {
    // SAFETY: our window's timer, on this thread; one not set only makes the call fail.
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_HINT) };
    if fade {
        hide_hint(s);
    } else {
        s.hint_up.set(false);
    }
}

/// A hint showing on the pin fades out.
pub(super) fn hide_hint(s: &PinState) {
    if !s.hint_up.replace(false) {
        return;
    }
    if let Some(c) = s.chrome.borrow().as_ref() {
        let _ = c.layer.hide_hint();
    }
    s.commit("its hint");
}

/// A drag of the pin by the main button.
#[derive(Debug, Clone, Copy)]
struct Drag {
    /// Where the pointer holds the pin, in its view (in the window, unless the view is cut).
    at: Point,
    /// The virtual desktop's bounds.
    desktop: Rect,
    /// How much of the pin stays on the desktop, in pixels.
    keep: i32,
    /// How far the pointer moves before the pin is picked up, in pixels.
    slop: i32,
    /// The pin is picked up: it moves with the pointer, under the move pointer, its shadow
    /// deeper.
    lifted: bool,
    /// Ctrl was down at the press: past the slop the picture is dragged out as a file
    /// ([`PinEvent::DragOut`]) and the pin stays.
    out: bool,
}

/// The pointer is at `client` in the window, which `drag` holds: once it has moved
/// [`Drag::slop`] from the press the pin is picked up, and the window moves so the point held
/// is under the pointer again, keeping a part to grab on the desktop. A drag begun with Ctrl
/// down lets go of the pin there instead and asks for its picture to be dragged out
/// ([`PinEvent::DragOut`]).
fn drag_to(hwnd: HWND, s: &PinState, mut drag: Drag, client: Point) {
    let msg_qpc = s.trace_on().then(vblank_guard::qpc_now);
    let placed = placed_now(hwnd, s);
    let held = Point {
        x: client.x - placed.offset.x,
        y: client.y - placed.offset.y,
    };
    if !drag.lifted {
        let (dx, dy) = (held.x - drag.at.x, held.y - drag.at.y);
        if dx * dx + dy * dy < drag.slop * drag.slop {
            return;
        }
        if drag.out {
            s.grab.set(None);
            // The drag-out takes the mouse itself.
            // SAFETY: releasing the mouse is harmless when this window does not hold it.
            let _ = unsafe { ReleaseCapture() };
            s.note(PinEvent::DragOut {
                id: s.id.get(),
                at: Point {
                    x: drag.at.x + placed.offset.x,
                    y: drag.at.y + placed.offset.y,
                },
            });
            return;
        }
        drag.lifted = true;
        s.grab.set(Some(drag));
        s.drag_boost.set(snip_render::ClockBoost::start());
        set_cursor(IDC_SIZEALL);
        lift(s, true);
        let cs = s.trace_on().then(vblank_guard::qpc_now);
        s.commit("its lift");
        let ce = s.trace_on().then(vblank_guard::qpc_now);
        if s.trace_on() {
            s.record_trace(hwnd, PinTraceKind::DragLift, msg_qpc, None, cs.zip(ce));
        }
    }
    let view = placed.view;
    let moved = view.translate(held.x - drag.at.x, held.y - drag.at.y);
    let pointer = Point {
        x: placed.window.left + client.x,
        y: placed.window.top + client.y,
    };
    let (to, screen) = with_screens(s, |layout| {
        let monitor = layout.nearest(pointer);
        (clamp_move(layout, moved, monitor), monitor.bounds)
    })
    .unwrap_or_else(|| {
        (
            pin_clamp_drag(moved, drag.desktop, drag.keep),
            placed.screen,
        )
    });
    if to != view {
        move_view_traced(hwnd, s, to, screen, msg_qpc, Some(PinTraceKind::Drag));
    }
}

/// Moves the window to `rect` (and sizes it, with `resize`), keeping its Z order and the
/// focus, with its follower ([`PinState::follower`]) to `chrome` in the same window call so
/// both move in the same frame. A move alone is one cheap call: the content is
/// DirectComposition's and moves with the window.
/// Returns whether the badge moved inside the chrome and needs a commit.
fn place(hwnd: HWND, s: &PinState, rect: Rect, chrome: Rect, resize: bool) -> bool {
    place_windows(hwnd, s, rect, chrome, resize);
    s.through.get() && sync_badge(hwnd, s)
}

/// [`place`]'s window calls.
fn place_windows(hwnd: HWND, s: &PinState, rect: Rect, chrome: Rect, resize: bool) {
    // No SWP_NOSENDCHANGING in the batch: although documented for it, DeferWindowPos
    // refuses that flag (ERROR_INVALID_PARAMETER), and every drag move then left the
    // follower behind. Single calls take it, and skip a message with it.
    let mut flags = SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE;
    let mut single = flags;
    if !resize {
        flags |= SWP_NOSIZE;
        single = flags | SWP_NOSENDCHANGING;
    }
    let (w, h) = (rect.width() as i32, rect.height() as i32);
    let Some((follower, _)) = s.follower.get() else {
        // SAFETY: our window; plain values.
        let _ = unsafe { SetWindowPos(hwnd, None, rect.left, rect.top, w, h, single) };
        return;
    };
    let (fx, fy, fw, fh) = (
        chrome.left,
        chrome.top,
        chrome.width() as i32,
        chrome.height() as i32,
    );
    // SAFETY: our windows; plain values. A failed batch is let go of by Windows.
    let moved = unsafe {
        BeginDeferWindowPos(2)
            .and_then(|d| DeferWindowPos(d, hwnd, None, rect.left, rect.top, w, h, flags))
            .and_then(|d| DeferWindowPos(d, follower, None, fx, fy, fw, fh, flags))
            .and_then(|d| EndDeferWindowPos(d))
    };
    if moved.is_err() {
        // Both windows still move, one call each, so the chrome never stays behind.
        // SAFETY: our windows; plain values.
        unsafe {
            let _ = SetWindowPos(hwnd, None, rect.left, rect.top, w, h, single);
            let _ = SetWindowPos(follower, None, fx, fy, fw, fh, single);
        }
    }
}

/// The window's rect on the virtual desktop; empty when it cannot be read.
pub(super) fn window_rect(hwnd: HWND) -> Rect {
    let mut r = RECT::default();
    // SAFETY: `r` is a live local; a bad handle makes the call fail.
    if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() {
        return Rect::default();
    }
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// Lets clicks through the window (closing) or not.
fn set_click_through(hwnd: HWND, on: bool) {
    // SAFETY: our window; plain values.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let t = WS_EX_TRANSPARENT.0 as isize;
        let next = if on { style | t } else { style & !t };
        if next != style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
        }
    }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: a plain read of this thread's key state.
    unsafe { GetKeyState(i32::from(vk)) < 0 }
}

/// A mouse message's point, in the window's client area.
fn client_point(lp: LPARAM) -> Point {
    Point {
        x: i32::from(lp.0 as u16 as i16),
        y: i32::from((lp.0 >> 16) as u16 as i16),
    }
}

/// A wheel or context-menu message's point, on the virtual desktop.
fn screen_point(lp: LPARAM) -> Point {
    client_point(lp)
}

/// Of our windows `hwnds`, the one lowest in the Z order (`None` when there are none or
/// none is found): a new pin goes directly under it, so under all of them.
pub(super) fn lowest_of(hwnds: &[HWND]) -> Option<HWND> {
    let mut lowest = None;
    for &h in hwnds {
        // Is any other one below `h`? Walk down from `h`.
        let mut next = h;
        let mut other_below = false;
        // Pins are topmost, and every topmost window is above every other: the walk stops at
        // the first window that is not topmost, so it covers the short topmost band only.
        for _ in 0..4096 {
            // SAFETY: a plain query; a gone window ends the walk.
            match unsafe { GetWindow(next, GW_HWNDNEXT) } {
                Ok(n) if !n.is_invalid() => {
                    if hwnds.contains(&n) {
                        other_below = true;
                        break;
                    }
                    // SAFETY: a plain query of a window's style.
                    let ex = unsafe { GetWindowLongPtrW(n, GWL_EXSTYLE) } as u32;
                    if ex & WS_EX_TOPMOST.0 == 0 {
                        break;
                    }
                    next = n;
                }
                _ => break,
            }
        }
        if !other_below {
            lowest = Some(h);
            break;
        }
    }
    lowest
}

/// Makes a hidden pin window.
fn create_window() -> Result<HWND, WinError> {
    // SAFETY: no module name: the handle of this program, which is never freed.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::new("pin: GetModuleHandleW", e.code().0))?;
    let instance = HINSTANCE::from(module);
    // The arrow at rest; the move pointer only while it is dragged ([`drag_to`]).
    // SAFETY: a system cursor; no module.
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        hCursor: cursor,
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `wc` is complete and its strings are static.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        let e = windows::core::Error::from_thread();
        if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(WinError::new("pin: RegisterClassExW", e.code().0));
        }
    }
    // SAFETY: the class is registered; its strings are static. The state is attached
    // after creation.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED,
            CLASS,
            NAME,
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|e| WinError::new("pin: CreateWindowExW", e.code().0))?;
    // A layered window shows nothing until its opacity is set; the pin's own opacity is
    // the compositor's ([`PinLayer::set_opacity`]), so this stays opaque. Layered, so it can
    // let clicks through while it closes.
    // SAFETY: our window; plain values.
    let _ = unsafe {
        SetLayeredWindowAttributes(
            hwnd,
            windows::Win32::Foundation::COLORREF(0),
            255,
            LWA_ALPHA,
        )
    };
    Ok(hwnd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snip_geometry::{Bitmap, Monitor, MonitorId, pin_size};
    use windows::Win32::UI::WindowsAndMessaging::{WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE};

    /// One monitor of 800 x 600 at the desktop's origin, in place of the real ones.
    const SCREEN: Rect = Rect {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    };

    fn rect(left: i32, top: i32, w: i32, h: i32) -> Rect {
        Rect {
            left,
            top,
            right: left + w,
            bottom: top + h,
        }
    }

    #[test]
    fn a_click_through_badge_stays_reachable_on_the_visible_part_of_the_pin() {
        for screen in [SCREEN, SCREEN.translate(-1600, -600)] {
            for scale in [100, 150, 225, 300] {
                for (dx, dy, w, h, zoom) in [
                    (180, 130, 320, 240, 1.0),
                    (-130, 30, 320, 240, 1.0),
                    (60, -55, 320, 240, 1.0),
                    (-580, -225, 1600, 1200, 2.0),
                    (-2000, -1900, 4000, 3100, 6.0),
                    (0, 0, 30, 20, 1.0),
                ] {
                    let view = rect(screen.left + dx, screen.top + dy, w, h);
                    let placed =
                        place_view(view, screen, snip_render::pin_chrome_margin(scale), zoom);
                    let corner = pin_badge(scale, w == 30).translate(view.left, view.top);
                    let target = badge_target(&placed, None, corner);
                    let visible = placed.chrome.intersect(&screen).unwrap();
                    assert_eq!(target.size(), corner.size());
                    assert_eq!(target.intersect(&visible), Some(target), "{placed:?}");
                    assert_eq!(target, corner.clamp_to(&visible));
                }
            }
        }
    }

    #[test]
    fn a_badge_stays_over_the_corner_across_monitors_but_out_of_a_gap() {
        let monitor = |id, bounds| Monitor {
            id: MonitorId(id),
            bounds,
            scale_percent: 100,
            hdr: false,
        };
        let left = SCREEN.translate(-800, 0);
        let layout = Layout::new(vec![monitor(1, left), monitor(2, SCREEN)]).unwrap();
        let gap =
            Layout::new(vec![monitor(1, left.translate(-80, 0)), monitor(2, SCREEN)]).unwrap();
        for x in [-50, 0] {
            let view = rect(x, 100, 400, 200);
            let placed = place_view(view, SCREEN, snip_render::pin_chrome_margin(100), 1.0);
            let corner = pin_badge(100, false).translate(x, 100);
            assert_eq!(badge_target(&placed, Some(&layout), corner), corner);
            assert_eq!(
                badge_target(&placed, Some(&gap), corner),
                corner.clamp_to(&SCREEN)
            );
        }
    }

    /// A hidden pin of a `w` x `h` picture at `at`, its monitor [`SCREEN`], its chrome shown
    /// once (as a hover shows it), so its zoom label can be painted in a zoom's commit.
    fn pin(w: u32, h: u32, at: Point) -> (super::super::PinManager, HWND, Rc<PinState>) {
        snip_win::set_dpi_awareness().unwrap();
        let renderer = Rc::new(Renderer::new(snip_render::Backend::Software).unwrap());
        let mut pins = super::super::PinManager::new(super::super::PinOptions {
            show: false,
            animate: Some(false),
        });
        let mut picture = Bitmap::new(Size { w, h });
        picture.bgra.fill(0xff);
        let id = pins.pin_bitmap(&renderer, &picture, at).unwrap();
        let s = Rc::clone(&pins.find(id).unwrap().window.state);
        let hwnd = HWND(pins.hwnd(id).unwrap() as *mut core::ffi::c_void);
        fake_screen(&s);
        pins.show_chrome(&renderer, id);
        pins.take_events();
        (pins, hwnd, s)
    }

    /// The pin's monitors are [`SCREEN`] alone.
    fn fake_screen(s: &PinState) {
        let screen = Monitor {
            id: MonitorId(1),
            bounds: SCREEN,
            scale_percent: 100,
            hdr: false,
        };
        s.screens.replace(Some(Layout::new(vec![screen]).unwrap()));
        let mut placed = s.placed.get();
        if placed.screen != Rect::default() {
            placed.screen = SCREEN;
            s.placed.set(placed);
        }
    }

    fn send(hwnd: HWND, msg: u32, wp: usize, p: Point) {
        let lp = LPARAM(((p.y as u16 as isize) << 16) | p.x as u16 as isize);
        // SAFETY: our hidden window, on this thread: a direct call.
        unsafe { SendMessageW(hwnd, msg, Some(WPARAM(wp)), Some(lp)) };
    }

    /// One Ctrl+wheel notch (`notches` < 0: out) at `at` on the desktop.
    fn ctrl_wheel(hwnd: HWND, notches: i16, at: Point) {
        let delta = (notches * 120) as u16 as usize;
        send(hwnd, WM_MOUSEWHEEL, (delta << 16) | MK_CONTROL, at);
    }

    fn chrome_rect(s: &PinState) -> Rect {
        window_rect(s.chrome.borrow().as_ref().unwrap().hwnd)
    }

    /// The label shows the new zoom from the step's own commit, and the manager's showing of
    /// the same news then shows nothing again.
    fn assert_labelled(pins: &super::super::PinManager, s: &PinState, zoom: f32) {
        let text = format!("{}%", (zoom * 100.0).round() as u32);
        assert!(s.label_shown.get(), "{text}: shown by the zoom");
        assert!(
            s.chrome.borrow().as_ref().unwrap().layer.label_shows(&text),
            "{text}"
        );
        let renderer = s.painter.borrow().clone().unwrap();
        pins.show_label(&renderer, s.id.get(), &text);
        assert!(!s.label_shown.get());
    }

    #[test]
    fn nudging_a_pin_stops_at_a_gap_but_crosses_a_shared_edge() {
        let (_pins, hwnd, s) = pin(100, 100, Point { x: 760, y: 100 });
        let monitor = |id, bounds| Monitor {
            id: MonitorId(id),
            bounds,
            scale_percent: 100,
            hdr: false,
        };
        let right = rect(800, 300, 800, 600);
        s.screens.replace(Some(
            Layout::new(vec![monitor(1, SCREEN), monitor(2, right)]).unwrap(),
        ));
        for _ in 0..5 {
            nudge(hwnd, &s, 10, 0);
        }
        let at_edge = window_rect(hwnd);
        assert_eq!(at_edge.left, 800 - PIN_GRAB_DIP);
        assert_eq!(at_edge.top, 100);
        move_view(hwnd, &s, rect(760, 400, 100, 100), SCREEN);
        for _ in 0..5 {
            nudge(hwnd, &s, 10, 0);
        }
        assert_eq!(window_rect(hwnd), rect(810, 400, 100, 100));
    }

    #[test]
    fn nudging_a_pin_stops_at_the_same_edge_as_dragging_it() {
        let (_pins, hwnd, s) = pin(120, 80, Point { x: 700, y: 120 });
        let right = rect(800, 300, 800, 600);
        let monitor = |id, bounds, scale_percent| Monitor {
            id: MonitorId(id),
            bounds,
            scale_percent,
            hdr: false,
        };
        let layout = Layout::new(vec![monitor(1, SCREEN, 100), monitor(2, right, 200)]).unwrap();
        let drag = Drag {
            at: Point { x: 1, y: 1 },
            desktop: layout.virtual_bounds(),
            keep: PIN_GRAB_DIP,
            slop: 3,
            lifted: true,
            out: false,
        };
        s.screens.replace(Some(layout));
        drag_to(hwnd, &s, drag, Point { x: 99, y: 1 });
        assert_eq!(window_rect(hwnd).left, 800 - PIN_GRAB_DIP);
        move_view(hwnd, &s, rect(1500, 400, 120, 80), right);
        drag_to(hwnd, &s, drag, Point { x: 99, y: 1 });
        assert_eq!(window_rect(hwnd).left, 1600 - 2 * PIN_GRAB_DIP);
    }

    #[test]
    fn a_keyboard_zoom_keeps_a_parked_pin_in_reach() {
        let (pins, hwnd, s) = pin(400, 200, Point { x: -376, y: 100 });
        let id = s.id.get();
        pins.zoom_by(id, -3);
        assert!(window_rect(hwnd).intersect(&SCREEN).is_some());
        assert!(s.zoom.get() < 1.0);
        pins.set_zoom(id, 1.0);
        assert!((window_rect(hwnd).right - 24).abs() <= 1);
    }

    #[test]
    fn zooming_out_after_a_dpi_change_never_enlarges_a_pin() {
        let (pins, hwnd, s) = pin(400, 200, Point { x: 200, y: 200 });
        let at = Point { x: 400, y: 300 };
        // A 48 DIP short side at the old DPI, now only 24 DIP.
        let zoom = min_zoom(hwnd, &s) / 2.0;
        set_zoom(hwnd, &s, zoom, at);
        ctrl_wheel(hwnd, -1, at);
        assert_eq!(s.zoom.get(), zoom);
        pins.zoom_by(s.id.get(), -1);
        assert_eq!(s.zoom.get(), zoom);
        ctrl_wheel(hwnd, 1, at);
        assert!((s.zoom.get() - zoom * 1.1).abs() < 1e-5);
        pins.zoom_by(s.id.get(), 1);
        assert!((s.zoom.get() - zoom * 1.1 * 1.1).abs() < 1e-5);
    }

    /// Ctrl+wheel in stops where the whole picture fills its monitor one way (400 % for
    /// 200 x 150 on 800 x 600), its window the picture's own still, and the label shows the
    /// zoom where it holds; a picture larger than its monitor at 100 % stays there on a turn
    /// in (the label showing "100%"), and zooms out.
    #[test]
    fn a_pins_zoom_stops_where_it_fills_its_monitor() {
        let (pins, hwnd, s) = pin(200, 150, Point { x: 300, y: 225 });
        let anchor = Point { x: 400, y: 300 };
        for _ in 0..40 {
            ctrl_wheel(hwnd, 1, anchor);
        }
        assert_eq!(s.zoom.get(), 4.0);
        let placed = s.placed.get();
        assert_eq!(placed.view.size(), SCREEN.size());
        assert_eq!(window_rect(hwnd), placed.view, "not cut");
        assert_eq!(placed.offset, Point::default());
        ctrl_wheel(hwnd, 1, anchor);
        assert_eq!(s.zoom.get(), 4.0);
        assert_eq!(window_rect(hwnd), placed.view);
        assert_labelled(&pins, &s, 4.0);
        ctrl_wheel(hwnd, -1, anchor);
        assert!((s.zoom.get() - 4.0 / 1.1).abs() < 1e-5);

        let (pins, hwnd, s) = pin(1000, 700, Point { x: -100, y: -50 });
        let view = s.placed.get().view;
        ctrl_wheel(hwnd, 1, Point { x: 400, y: 300 });
        ctrl_wheel(hwnd, 1, Point { x: 400, y: 300 });
        assert_eq!(s.zoom.get(), 1.0);
        assert_eq!(window_rect(hwnd), view, "its own size, not cut");
        assert_labelled(&pins, &s, 1.0);
        ctrl_wheel(hwnd, -1, Point { x: 400, y: 300 });
        assert!((s.zoom.get() - 1.0 / 1.1).abs() < 1e-3);
    }

    /// A pin zoomed in past its monitor (zoomed on a larger one, its monitor now this one)
    /// shows only its part there and holds its zoom on a turn in. Zoomed out, each Ctrl+wheel
    /// step zooms the picture around the pointer inside a window (and a chrome's window) that
    /// stays the monitor's while the view covers it, so no window moves, and its label comes
    /// in the step's own commit, kept on the monitor. A drag moves the picture inside, not the
    /// window. Once it fits, its windows are the picture at its zoom again, the chrome round it.
    #[test]
    fn a_pin_zoomed_in_past_its_monitor_moves_no_window() {
        let picture = Size { w: 200, h: 150 };
        let (pins, hwnd, s) = pin(200, 150, Point { x: 300, y: 225 });
        let anchor = Point { x: 400, y: 300 };
        let margin = margin_of(&s);
        assert!(margin > 0, "the chrome follows the pin");
        set_zoom(hwnd, &s, snip_geometry::PIN_MAX_ZOOM, anchor);
        let cut_to_screen = |s: &PinState| {
            let placed = s.placed.get();
            assert_eq!(window_rect(hwnd), SCREEN, "cut to its monitor");
            assert_eq!(chrome_rect(s), SCREEN);
            assert_eq!(
                placed.offset,
                Point {
                    x: placed.view.left,
                    y: placed.view.top
                }
            );
        };
        cut_to_screen(&s);
        // A turn in holds there, the label showing it.
        let held = s.placed.get();
        ctrl_wheel(hwnd, 1, anchor);
        assert_eq!(s.zoom.get(), snip_geometry::PIN_MAX_ZOOM);
        assert_eq!(s.placed.get(), held);
        assert_labelled(&pins, &s, snip_geometry::PIN_MAX_ZOOM);

        // A drag moves the picture inside the window: the window stays.
        let offset = s.placed.get().offset;
        send(hwnd, WM_LBUTTONDOWN, 0, anchor);
        // The press reads the real monitors: the made-up one again.
        fake_screen(&s);
        send(hwnd, WM_MOUSEMOVE, 0x0001, Point { x: 450, y: 320 });
        send(hwnd, WM_LBUTTONUP, 0, Point { x: 450, y: 320 });
        assert_eq!(window_rect(hwnd), SCREEN);
        assert_eq!(
            s.placed.get().offset,
            Point {
                x: offset.x + 50,
                y: offset.y + 20
            }
        );

        // Zoomed out: the window stays the monitor's while the view covers it, then is the
        // picture's own once it fits.
        let anchor = Point { x: 450, y: 320 };
        let mut cut = 0;
        while s.zoom.get() > 1.0 {
            let before = s.placed.get();
            ctrl_wheel(hwnd, -1, anchor);
            let placed = s.placed.get();
            let zoom = s.zoom.get();
            // The picture under the pointer stays under it.
            assert_eq!(
                placed.view,
                pin_zoom_around(before.view, picture, zoom, anchor)
            );
            assert_labelled(&pins, &s, zoom);
            if placed.view.width() > 800 || placed.view.height() > 600 {
                // Its part on the monitor, all of it while the view covers it.
                cut += 1;
                let window = placed.view.intersect(&SCREEN).unwrap();
                assert_eq!(window_rect(hwnd), window, "{zoom}: cut to its monitor");
                assert_eq!(
                    placed.offset,
                    Point {
                        x: placed.view.left - window.left,
                        y: placed.view.top - window.top
                    }
                );
                if placed.view.intersect(&SCREEN) == Some(SCREEN) {
                    assert_eq!(window, SCREEN);
                    assert_eq!(chrome_rect(&s), SCREEN);
                }
                continue;
            }
            assert_eq!(window_rect(hwnd), placed.view, "{zoom}: as before");
            assert_eq!(
                chrome_rect(&s),
                rect(
                    placed.view.left - margin,
                    placed.view.top - margin,
                    placed.view.width() as i32 + 2 * margin,
                    placed.view.height() as i32 + 2 * margin
                )
            );
            assert_eq!(placed.offset, Point::default());
        }
        assert!(cut >= 5, "{cut} steps past the monitor");
        assert_eq!(window_rect(hwnd).size(), pin_size(picture, 1.0));
    }

    /// On a pin cut to its monitor the close button is where the view's top-right corner is,
    /// in the window's pixels: hovering it there lights it, and a click there closes the pin.
    #[test]
    fn a_cut_pins_close_button_is_hit_where_it_shows() {
        let (_pins, hwnd, s) = pin(100, 200, Point { x: 20, y: 50 });
        // 400 % around the picture's top-right corner: 400 x 800, taller than the monitor,
        // its left part off it.
        set_zoom(hwnd, &s, 4.0, Point { x: 120, y: 50 });
        let placed = s.placed.get();
        assert_eq!(placed.view, rect(-280, 50, 400, 800));
        assert_eq!(window_rect(hwnd), rect(0, 50, 120, 550));
        assert_eq!(placed.offset, Point { x: -280, y: 0 });
        let button = close_button(hwnd, &s).expect("room for the button");
        let small = s.chrome.borrow().as_ref().unwrap().layer.small();
        let in_view = pin_close_button(placed.view.size(), scale_of(hwnd), small).unwrap();
        assert_eq!(button, in_view.translate(-280, 0));
        assert!(
            button.right <= 120 && button.left >= 0,
            "{button:?} in the window"
        );
        let middle = centre(button);
        send(hwnd, WM_MOUSEMOVE, 0, middle);
        assert!(s.button_hot.get(), "lit");
        send(hwnd, WM_LBUTTONDOWN, 0x0001, middle);
        send(hwnd, WM_LBUTTONUP, 0, middle);
        assert!(s.closing.get(), "closed by its button");
    }

    /// Hiding, making click-through, closing, parking, or resetting a pin mid-drag must drop
    /// its DRR clock boost and clear `grab` (so neither the boost nor mouse capture leaks).
    #[test]
    fn hide_click_through_and_close_drop_drag_boost_and_grab() {
        let drag = Drag {
            at: Point { x: 10, y: 10 },
            desktop: SCREEN,
            keep: 40,
            slop: 4,
            lifted: true,
            out: false,
        };
        let arm = |s: &PinState| -> bool {
            s.grab.set(Some(drag));
            let boost = snip_render::ClockBoost::start();
            let had_boost = boost.is_some();
            s.drag_boost.set(boost);
            had_boost
        };

        // 1. hide() mid-drag
        let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        let had_boost = arm(&s);
        hide(hwnd, &s, false);
        assert!(s.grab.get().is_none(), "hide clears grab");
        if had_boost {
            assert!(
                s.drag_boost.take().is_none(),
                "hide must drop drag_boost instead of leaking a DRR boost"
            );
        }

        // 2. click_through(true) mid-drag
        let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        let had_boost = arm(&s);
        click_through(hwnd, &s, true);
        assert!(s.grab.get().is_none(), "click_through clears grab");
        if had_boost {
            assert!(
                s.drag_boost.take().is_none(),
                "click_through(true) must drop drag_boost"
            );
        }

        // 3. start_close() mid-drag
        let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        let had_boost = arm(&s);
        start_close(hwnd, &s);
        assert!(s.grab.get().is_none(), "start_close clears grab");
        if had_boost {
            assert!(
                s.drag_boost.take().is_none(),
                "start_close must drop drag_boost"
            );
        }

        // 4. park() and reset() mid-drag
        let (pins, _hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        let w = &pins.pins[0].window;
        let had_boost = arm(&s);
        w.park();
        assert!(s.grab.get().is_none(), "park clears grab");
        if had_boost {
            assert!(s.drag_boost.take().is_none(), "park must drop drag_boost");
        }
        let had_boost = arm(&s);
        w.reset(PinId(99), Size { w: 120, h: 80 }, false);
        assert!(s.grab.get().is_none(), "reset clears grab");
        if had_boost {
            assert!(s.drag_boost.take().is_none(), "reset must drop drag_boost");
        }
    }

    /// Secondary-monitor DPI changes and taskbar work-area changes (`SPI_SETWORKAREA`) must
    /// clear the pin's cached monitor layout so subsequent drags/zooms do not use stale bounds.
    #[test]
    fn dpi_and_work_area_changes_clear_cached_pin_screens() {
        use windows::Win32::UI::WindowsAndMessaging::SPI_SETWORKAREA;
        let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        assert!(s.screens.borrow().is_some());
        send(hwnd, WM_DPICHANGED, (144 << 16) | 144, Point::default());
        assert!(
            s.screens.borrow().is_none(),
            "WM_DPICHANGED must clear cached pin screens"
        );

        fake_screen(&s);
        assert!(s.screens.borrow().is_some());
        send(
            hwnd,
            WM_SETTINGCHANGE,
            SPI_SETWORKAREA.0 as usize,
            Point::default(),
        );
        assert!(
            s.screens.borrow().is_none(),
            "WM_SETTINGCHANGE(SPI_SETWORKAREA) must clear cached pin screens"
        );
    }

    /// The pin's per-window presentation trace records drag, zoom, and nudge events with
    /// placement and commit timestamps, flushes on drag end/close, and stays off by default.
    #[test]
    fn pin_presentation_trace_records_drag_zoom_and_nudge() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-pin-trace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pin-trace.csv");

        let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        assert!(s.trace.borrow().is_none(), "off unless configured");
        s.set_trace(Some(PinTrace::for_path_for_test(
            file.clone(),
            vblank_guard::qpc_freq(),
            s.id.get().0,
        )));
        let start = Point { x: 40, y: 40 };
        send(hwnd, WM_LBUTTONDOWN, 0x0001, start);
        fake_screen(&s);
        send(hwnd, WM_MOUSEMOVE, 0x0001, Point { x: 70, y: 55 });
        send(hwnd, WM_MOUSEMOVE, 0x0001, Point { x: 90, y: 65 });
        send(hwnd, WM_LBUTTONUP, 0, Point { x: 90, y: 65 });
        ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
        nudge(hwnd, &s, 10, 0);
        s.flush_trace();

        assert!(file.exists(), "flushed trace file");
        let text = std::fs::read_to_string(&file).unwrap();
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some(crate::frame_trace::PIN_COLUMNS));
        let session = lines.next().expect("session header");
        assert!(session.starts_with("# pin_session pin_id="));
        let data: Vec<&str> = lines.collect();
        let cols = crate::frame_trace::PIN_COLUMNS.split(',').count();
        for row in &data {
            assert_eq!(row.split(',').count(), cols, "row={row}");
        }
        assert!(
            data.iter().any(|r| r.contains(",drag,")),
            "records drag events: {data:?}"
        );
        assert!(
            data.iter().any(|r| r.contains(",zoom,")),
            "records zoom events: {data:?}"
        );
        assert!(
            data.iter().any(|r| r.contains(",nudge,")),
            "records nudge events: {data:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pin_comp(
        refreshes: u32,
        vblank: u64,
        presented_time: u64,
    ) -> compositor_stats::DetailedCounts {
        compositor_stats::DetailedCounts {
            frame: u64::from(refreshes),
            presents: refreshes,
            refreshes,
            vblank_duration: vblank,
            presented_time,
        }
    }

    fn seed_pin_gate(s: &PinState, vrr: bool) {
        let freq = vblank_guard::qpc_freq();
        let p240 = std::time::Duration::from_nanos(4_166_667);
        let p240_ticks = (freq as f64 / 240.0).round() as u64;
        let p60_ticks = (freq as f64 / 60.0).round() as u64;
        let mut gate = PinBoostGate::default();
        gate.set_nominal_for_test(Some(p240));
        gate.seed_baseline(Some(pin_comp(100, p240_ticks, 10_000_000)));
        s.boost_gate.set(gate);
        let mut q = s.boost_samples.borrow_mut();
        q.clear();
        let step_ticks = if vrr { p60_ticks } else { p240_ticks };
        let mut r = 100u32;
        let mut pt = 10_000_000u64;
        for _ in 0..24 {
            r += 20;
            pt += 20 * step_ticks;
            q.push_back(Some(pin_comp(r, p240_ticks, pt)));
        }
    }

    /// Failing-first test: under VRR/DRR, zooming, animated hover/leave, and animated close hold
    /// a timed compositor clock boost (`motion_boost`) and drop it cleanly on timer expiry, hide,
    /// close completion, park, and reset (zero idle boosts or timers); on a fixed-rate desktop,
    /// none of them acquires a boost or arms `TIMER_BOOST`.
    #[test]
    fn pin_zoom_hover_and_close_hold_timed_motion_boost_without_leaking() {
        let Some(probe) = snip_render::ClockBoost::start() else {
            return;
        };
        drop(probe);

        // 0. Fixed-rate 240 Hz desktop: zero boosts and zero timer arms across zoom, hover, close.
        let (_fixed_pins, fixed_hwnd, fixed_s) = pin(120, 80, Point { x: 100, y: 100 });
        seed_pin_gate(&fixed_s, false);
        fixed_s.boost_sample_queries.set(0);
        for _ in 0..10 {
            ctrl_wheel(fixed_hwnd, 1, Point { x: 160, y: 140 });
        }
        assert!(
            !fixed_s.has_motion_boost(),
            "fixed 240 Hz desktop must not acquire motion_boost on zoom"
        );
        assert_eq!(
            fixed_s.boost_timer_arms.get(),
            0,
            "fixed 240 Hz desktop must not arm TIMER_BOOST on zoom"
        );
        assert_eq!(
            fixed_s.boost_sample_queries.get(),
            1,
            "fixed 240 Hz zoom burst must skip repeated compositor stat queries"
        );
        fixed_s.animate.set(true);
        send(fixed_hwnd, WM_MOUSEMOVE, 0, Point { x: 40, y: 40 });
        assert!(
            !fixed_s.has_motion_boost(),
            "fixed 240 Hz desktop must not acquire motion_boost on hover"
        );
        send(fixed_hwnd, WM_MOUSELEAVE, 0, Point::default());
        assert!(!fixed_s.has_motion_boost());
        start_close(fixed_hwnd, &fixed_s);
        assert!(
            !fixed_s.has_motion_boost(),
            "fixed 240 Hz desktop must not acquire motion_boost on close"
        );
        assert_eq!(fixed_s.boost_timer_arms.get(), 0);

        let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        seed_pin_gate(&s, true);
        assert!(
            !s.has_motion_boost(),
            "idle pin holds no motion clock boost"
        );

        // 1. Ctrl+wheel zoom holds motion_boost under VRR and drops it when TIMER_BOOST fires.
        ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
        assert!(
            s.has_motion_boost(),
            "Ctrl+wheel zoom must acquire a timed motion clock boost under VRR"
        );
        send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
        assert!(
            !s.has_motion_boost(),
            "TIMER_BOOST expiry must drop motion_boost"
        );

        // 2. Hover enter/leave with animations off does not acquire a boost; with animations on
        //    it acquires motion_boost under VRR and drops it cleanly on TIMER_BOOST.
        send(hwnd, WM_MOUSEMOVE, 0, Point { x: 40, y: 40 });
        assert!(
            !s.has_motion_boost(),
            "non-animated hover must not acquire motion_boost"
        );
        send(hwnd, WM_MOUSELEAVE, 0, Point::default());
        s.animate.set(true);
        send(hwnd, WM_MOUSEMOVE, 0, Point { x: 40, y: 40 });
        assert!(
            s.has_motion_boost(),
            "animated hover enter must acquire motion_boost under VRR"
        );
        send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
        assert!(!s.has_motion_boost());
        send(hwnd, WM_MOUSELEAVE, 0, Point::default());
        assert!(
            s.has_motion_boost(),
            "animated hover leave must acquire motion_boost under VRR"
        );
        send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
        assert!(!s.has_motion_boost());

        // 3. Animated close holds motion_boost during the fade and drops it on TIMER_CLOSED.
        start_close(hwnd, &s);
        assert!(
            s.has_motion_boost(),
            "animated close fade must hold motion_boost under VRR"
        );
        send(hwnd, WM_TIMER, TIMER_CLOSED, Point::default());
        assert!(
            !s.has_motion_boost(),
            "completed close must drop motion_boost"
        );

        // 4. Non-animated hide, park, and reset mid-zoom never leak motion_boost.
        let (pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        seed_pin_gate(&s, true);
        ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
        assert!(s.has_motion_boost());
        hide(hwnd, &s, false);
        assert!(!s.has_motion_boost(), "hide must drop motion_boost");

        let w = &pins.pins[0].window;
        w.reset(PinId(77), Size { w: 120, h: 80 }, false);
        fake_screen(&s);
        seed_pin_gate(&s, true);
        ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
        assert!(s.has_motion_boost());
        w.park();
        assert!(!s.has_motion_boost(), "park must drop motion_boost");

        w.reset(PinId(78), Size { w: 120, h: 80 }, false);
        fake_screen(&s);
        seed_pin_gate(&s, true);
        ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
        assert!(s.has_motion_boost());
        w.reset(PinId(79), Size { w: 120, h: 80 }, false);
        assert!(!s.has_motion_boost(), "reset must drop motion_boost");
    }

    /// Failing-first test: a smooth zoom burst under VRR must arm `TIMER_BOOST` once and
    /// extend via `boost_extended` rather than resetting the Win32 timer on every changed step.
    #[test]
    fn pin_zoom_burst_does_not_reset_boost_timer_on_every_step() {
        let Some(probe) = snip_render::ClockBoost::start() else {
            return;
        };
        drop(probe);

        let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        seed_pin_gate(&s, true);
        for _ in 0..8 {
            ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
        }
        assert!(s.has_motion_boost(), "VRR zoom burst acquires motion_boost");
        assert_eq!(
            s.boost_timer_arms.get(),
            1,
            "zoom burst must arm TIMER_BOOST once, not reset on every step; armed {} times",
            s.boost_timer_arms.get()
        );
        // First TIMER_BOOST tick consumes the extension and keeps boost alive; second drops it.
        send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
        assert!(
            s.has_motion_boost(),
            "extended boost must survive the first TIMER_BOOST tick"
        );
        send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
        assert!(
            !s.has_motion_boost(),
            "idle TIMER_BOOST tick must drop motion_boost"
        );
    }

    /// Failing-first test: moving a pin at identical DPI from a 60 Hz monitor to a 240 Hz
    /// monitor (no `WM_DPICHANGED` or `WM_DISPLAYCHANGE`) must invalidate `PinBoostGate`'s
    /// cached nominal period and fixed-zoom skip counter so VRR stretching (e.g. 90 Hz /
    /// 11.1 ms, which is faster than 60 Hz's 16.67 ms) is detected on the 240 Hz monitor.
    #[test]
    fn pin_same_dpi_move_from_60hz_to_240hz_invalidates_cached_nominal_period() {
        let Some(probe) = snip_render::ClockBoost::start() else {
            return;
        };
        drop(probe);

        let screen_60 = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let screen_240 = Rect {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        let (_pins, hwnd, s) = pin(120, 80, Point { x: 100, y: 100 });
        let layout = Layout::new(vec![
            Monitor {
                id: MonitorId(1),
                bounds: screen_60,
                scale_percent: 100,
                hdr: false,
            },
            Monitor {
                id: MonitorId(2),
                bounds: screen_240,
                scale_percent: 100,
                hdr: false,
            },
        ])
        .unwrap();
        s.screens.replace(Some(layout));
        s.test_screen_hz
            .replace(vec![(screen_60, 60.0), (screen_240, 240.0)]);
        move_view(
            hwnd,
            &s,
            Rect {
                left: 100,
                top: 100,
                right: 220,
                bottom: 180,
            },
            screen_60,
        );

        let freq = vblank_guard::qpc_freq();
        let p60_ticks = (freq as f64 / 60.0).round() as u64;
        let p90_ticks = (freq as f64 / 90.0).round() as u64;
        let p240_ticks = (freq as f64 / 240.0).round() as u64;

        // Seed fresh gate on the 60 Hz monitor (no test_period_locked!) and confirm fixed 60 Hz
        // during zoom (which caches nominal_period = 16.67 ms and sets fixed_zoom_skips = 64).
        let mut gate = PinBoostGate::default();
        gate.seed_baseline(Some(pin_comp(100, p60_ticks, 10_000_000)));
        s.boost_gate.set(gate);
        {
            let mut q = s.boost_samples.borrow_mut();
            q.clear();
            q.push_back(Some(pin_comp(120, p60_ticks, 10_000_000 + 20 * p60_ticks)));
        }
        ctrl_wheel(hwnd, 1, Point { x: 160, y: 140 });
        assert!(
            !s.has_motion_boost(),
            "fixed 60 Hz screen must not acquire motion_boost"
        );
        let p60 = s
            .boost_gate
            .get()
            .nominal_period
            .expect("60 Hz nominal period cached");
        assert!(
            (p60.as_secs_f64() - 1.0 / 60.0).abs() < 1e-4,
            "expected ~60 Hz cached period, got {p60:?}"
        );

        // Move the pin at identical 100% DPI onto the 240 Hz screen (no WM_DPICHANGED /
        // WM_DISPLAYCHANGE).
        move_view(
            hwnd,
            &s,
            Rect {
                left: 2020,
                top: 100,
                right: 2140,
                bottom: 180,
            },
            screen_240,
        );
        assert!(
            s.boost_gate.get().nominal_period.is_none(),
            "moving pin to another screen at the same DPI must invalidate cached nominal_period"
        );

        // Now zoom on the 240 Hz screen while VRR is stretched to 90 Hz (11.1 ms/refresh:
        // stretched relative to 240 Hz's 4.17 ms, but faster than the old 60 Hz's 16.67 ms!).
        {
            let mut q = s.boost_samples.borrow_mut();
            q.clear();
            q.push_back(Some(pin_comp(200, p240_ticks, 20_000_000)));
            q.push_back(Some(pin_comp(220, p240_ticks, 20_000_000 + 20 * p90_ticks)));
        }
        ctrl_wheel(hwnd, 1, Point { x: 2080, y: 140 });
        ctrl_wheel(hwnd, 1, Point { x: 2080, y: 140 });
        let p240 = s
            .boost_gate
            .get()
            .nominal_period
            .expect("240 Hz nominal period refreshed on new screen");
        assert!(
            (p240.as_secs_f64() - 1.0 / 240.0).abs() < 1e-4,
            "expected ~240 Hz refreshed period after move, got {p240:?}"
        );
        assert!(
            s.has_motion_boost(),
            "90 Hz VRR on 240 Hz screen must acquire motion_boost after same-DPI move from 60 Hz"
        );
        send(hwnd, WM_TIMER, TIMER_BOOST, Point::default());
        assert!(!s.has_motion_boost());
    }

    /// Failing-first test (Astra geometry repro): a 400 px wide pin starting at `[1705, 2105)`
    /// across an equal-DPI monitor boundary at `x = 1920` (left: fixed 60 Hz, right: 240 Hz
    /// stretched to 90 Hz) zoomed out around pointer `x = 2005` sets `Placed.screen` to the
    /// right monitor on step 1 while the window's largest area is still on the left (~1914),
    /// then crosses onto the right monitor (~1922) on a later step while `Placed.screen` stays
    /// unchanged. Checking the actual monitor after placement and before trusting
    /// `fixed_zoom_skips` must clear any stale 60 Hz skips immediately on crossing and boost
    /// Monitor 2 without querying refresh rate or stats on steady same-monitor skip steps.
    #[test]
    fn pin_zoom_across_monitor_boundary_checks_actual_monitor_before_skipping() {
        let Some(probe) = snip_render::ClockBoost::start() else {
            return;
        };
        drop(probe);

        let screen_60 = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let screen_240 = Rect {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        let freq = vblank_guard::qpc_freq();
        let p60_ticks = (freq as f64 / 60.0).round() as u64;
        let p90_ticks = (freq as f64 / 90.0).round() as u64;
        let p240_ticks = (freq as f64 / 240.0).round() as u64;
        let anchor = Point { x: 2005, y: 300 };

        let setup_two_mon_pin = || {
            let (pins, hwnd, s) = pin(400, 400, Point { x: 1705, y: 100 });
            let layout = Layout::new(vec![
                Monitor {
                    id: MonitorId(1),
                    bounds: screen_60,
                    scale_percent: 100,
                    hdr: false,
                },
                Monitor {
                    id: MonitorId(2),
                    bounds: screen_240,
                    scale_percent: 100,
                    hdr: false,
                },
            ])
            .unwrap();
            s.screens.replace(Some(layout));
            s.test_screen_hz
                .replace(vec![(screen_60, 60.0), (screen_240, 240.0)]);
            move_view(
                hwnd,
                &s,
                Rect {
                    left: 1705,
                    top: 100,
                    right: 2105,
                    bottom: 500,
                },
                screen_60,
            );
            s.boost_gate.set(PinBoostGate::default());
            let mut r1 = 100u32;
            let mut pt1 = 10_000_000u64;
            let mut r2 = 200u32;
            let mut pt2 = 20_000_000u64;
            s.boost_target_sampler.replace(Some(Box::new(move |target| {
                let tid = target.map(|k| k.vid_pn_target_id).unwrap_or(0);
                if tid == 1 {
                    r1 += 20;
                    pt1 += 20 * p60_ticks;
                    Some(pin_comp(r1, p60_ticks, pt1))
                } else if tid == 2 {
                    r2 += 20;
                    pt2 += 20 * p90_ticks;
                    Some(pin_comp(r2, p240_ticks, pt2))
                } else {
                    None
                }
            })));
            s.boost_hz_queries.set(0);
            s.boost_sample_queries.set(0);
            (pins, hwnd, s)
        };

        // Part 1: Astra's exact unseeded 2-notch geometry repro.
        let (_pins1, hwnd1, s1) = setup_two_mon_pin();
        assert_eq!(s1.lookup_monitor(hwnd1), 1);

        // Notch 1: Placed.screen flips to right monitor, but window center is ~1914 (still Mon 1).
        ctrl_wheel(hwnd1, -1, anchor);
        let r_step1 = window_rect(hwnd1);
        assert!(
            centre(r_step1).x < 1920,
            "step 1 window must still center on Monitor 1, got {r_step1:?}"
        );
        assert_eq!(s1.placed.get().screen, screen_240);
        assert_eq!(s1.boost_gate.get().monitor, 1);
        assert!(!s1.has_motion_boost());

        // Notch 2: window center crosses x=1920 (~1922, now Mon 2!) while Placed.screen stays
        // screen_240. Boost check must run after placement and immediately switch to Mon 2 (240 Hz)
        // with zero stale skips from Mon 1.
        ctrl_wheel(hwnd1, -1, anchor);
        let r_step2 = window_rect(hwnd1);
        assert!(
            centre(r_step2).x > 1920,
            "step 2 window must cross onto Monitor 2, got {r_step2:?}"
        );
        assert_eq!(
            s1.boost_gate.get().monitor,
            2,
            "crossing onto Monitor 2 must update boost_gate.monitor immediately after placement"
        );
        assert_eq!(
            s1.boost_gate.get().fixed_zoom_skips,
            0,
            "crossing onto Monitor 2 must not carry stale skips from Monitor 1"
        );
        let p240 = s1
            .boost_gate
            .get()
            .nominal_period
            .expect("240 Hz period resolved on Monitor 2");
        assert!(
            (p240.as_secs_f64() - 1.0 / 240.0).abs() < 1e-4,
            "expected ~240 Hz period on Monitor 2, got {p240:?}"
        );

        // Notch 3 on Monitor 2: detects 90 Hz stretch against 240 Hz and acquires motion_boost
        // without re-querying monitor Hz.
        let hz_before_step3 = s1.boost_hz_queries.get();
        ctrl_wheel(hwnd1, -1, anchor);
        assert_eq!(
            s1.boost_hz_queries.get(),
            hz_before_step3,
            "steady zoom on Monitor 2 must not re-query refresh rate"
        );
        assert!(
            s1.has_motion_boost(),
            "stretched 90 Hz Monitor 2 must acquire motion_boost instead of skipping for 64 steps"
        );
        send(hwnd1, WM_TIMER, TIMER_BOOST, Point::default());
        assert!(!s1.has_motion_boost());

        // Part 2: fixed_zoom_skips == 64 is ALREADY armed on Monitor 1 before crossing x=1920,
        // and steady same-monitor skip steps perform zero Hz and zero stats queries.
        let (_pins2, hwnd2, s2) = setup_two_mon_pin();
        let wheel_units = |hwnd: HWND, units: i16| {
            let delta = units as u16 as usize;
            send(hwnd, WM_MOUSEWHEEL, (delta << 16) | MK_CONTROL, anchor);
        };
        // Two half-notch zoom-outs keep the window centered on Monitor 1 (~1910 then ~1914) and
        // confirm fixed 60 Hz -> sets fixed_zoom_skips = 64 on Monitor 1.
        wheel_units(hwnd2, -60);
        assert!(centre(window_rect(hwnd2)).x < 1920);
        wheel_units(hwnd2, -60);
        assert!(centre(window_rect(hwnd2)).x < 1920);
        assert_eq!(s2.boost_gate.get().monitor, 1);
        assert_eq!(
            s2.boost_gate.get().fixed_zoom_skips,
            FIXED_ZOOM_RECHECK_STEPS,
            "two steps on fixed 60 Hz Monitor 1 must arm 64 skips"
        );
        assert!(!s2.has_motion_boost());

        // Steady step still on Monitor 1: must skip with 0 Hz queries and 0 stats queries.
        let hz_before_skip = s2.boost_hz_queries.get();
        let stats_before_skip = s2.boost_sample_queries.get();
        wheel_units(hwnd2, -12);
        assert!(centre(window_rect(hwnd2)).x < 1920);
        assert_eq!(
            s2.boost_hz_queries.get(),
            hz_before_skip,
            "same-monitor skip step must never query refresh rate"
        );
        assert_eq!(
            s2.boost_sample_queries.get(),
            stats_before_skip,
            "same-monitor skip step must never query compositor stats"
        );
        assert_eq!(
            s2.boost_gate.get().fixed_zoom_skips,
            FIXED_ZOOM_RECHECK_STEPS - 1
        );

        // Next full-notch zoom-out crosses x=1920 onto Monitor 2 while 63 skips remain and
        // Placed.screen is already screen_240.
        let hz_before_cross = s2.boost_hz_queries.get();
        wheel_units(hwnd2, -120);
        assert!(
            centre(window_rect(hwnd2)).x > 1920,
            "expected crossing onto Monitor 2, got {:?}",
            window_rect(hwnd2)
        );
        assert_eq!(
            s2.boost_gate.get().monitor,
            2,
            "active fixed_zoom_skips must not suppress monitor-change check on crossing"
        );
        assert_eq!(s2.boost_gate.get().fixed_zoom_skips, 0);
        assert_eq!(
            s2.boost_hz_queries.get(),
            hz_before_cross + 1,
            "crossing monitors queries refresh rate exactly once"
        );

        // Following step on Monitor 2 boosts immediately with 0 extra Hz queries.
        let hz_after_cross = s2.boost_hz_queries.get();
        wheel_units(hwnd2, -120);
        assert_eq!(s2.boost_hz_queries.get(), hz_after_cross);
        assert!(
            s2.has_motion_boost(),
            "zooming on stretched Monitor 2 after clearing stale skips must acquire motion_boost"
        );
        send(hwnd2, WM_TIMER, TIMER_BOOST, Point::default());
        assert!(!s2.has_motion_boost());

        // Part 3: standalone PinBoostGate::needs_boost check (matching headless extraction).
        let mut gate = PinBoostGate::default();
        let hz_calls = Cell::new(0u32);
        let stat_calls = Cell::new(0u32);
        let mut r1 = 100u32;
        let mut pt1 = 10_000_000u64;
        let mut r2 = 200u32;
        let mut pt2 = 20_000_000u64;
        let mut step_gate = |g: &mut PinBoostGate, cur_mon: isize| {
            g.needs_boost(
                true,
                || cur_mon,
                |m| {
                    hz_calls.set(hz_calls.get() + 1);
                    (
                        Some(if cur_mon == 1 { 60.0 } else { 240.0 }),
                        Some(snip_win::DisplayTargetKey {
                            adapter_low: 0x3001,
                            adapter_high: 0,
                            vid_pn_source_id: m as u32,
                            vid_pn_target_id: m as u32,
                        }),
                    )
                },
                |key| {
                    stat_calls.set(stat_calls.get() + 1);
                    if key.map(|k| k.vid_pn_target_id) == Some(1) {
                        r1 += 20;
                        pt1 += 20 * p60_ticks;
                        Some(pin_comp(r1, p60_ticks, pt1))
                    } else {
                        r2 += 20;
                        pt2 += 20 * p90_ticks;
                        Some(pin_comp(r2, p240_ticks, pt2))
                    }
                },
                freq,
            )
        };
        assert!(!step_gate(&mut gate, 1)); // seed Mon 1
        assert!(!step_gate(&mut gate, 1)); // confirm fixed 60 Hz -> 64 skips
        assert_eq!(gate.fixed_zoom_skips, FIXED_ZOOM_RECHECK_STEPS);
        assert_eq!(hz_calls.get(), 1);
        assert_eq!(stat_calls.get(), 2);
        for _ in 0..10 {
            assert!(!step_gate(&mut gate, 1));
        }
        assert_eq!(hz_calls.get(), 1, "same-monitor skips must not query Hz");
        assert_eq!(
            stat_calls.get(),
            2,
            "same-monitor skips must not query stats"
        );
        assert!(!step_gate(&mut gate, 2)); // switches to Mon 2 immediately, seeds Mon 2
        assert_eq!(gate.monitor, 2);
        assert_eq!(gate.fixed_zoom_skips, 0);
        assert_eq!(hz_calls.get(), 2);
        assert_eq!(stat_calls.get(), 3);
        assert!(
            step_gate(&mut gate, 2),
            "second call on stretched Mon 2 must request boost"
        );
        assert_eq!(hz_calls.get(), 2);
    }
}
