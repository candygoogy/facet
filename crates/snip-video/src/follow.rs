//! Keeps the border and the record bar on the recorded window (Window mode), and where the
//! screens are.
//!
//! While a window is recorded, an out-of-context WinEvent hook hears that window's
//! process move or resize its windows (`EVENT_OBJECT_LOCATIONCHANGE`) and minimise or
//! restore them (`EVENT_SYSTEM_MINIMIZESTART`/`END`), as `snip_win::on_top` hears the
//! foreground change: nothing is loaded into the other program, and the events come to
//! this thread's message loop. The callback only notes that the window changed
//! ([`take_changed`]); the loop then reads where it is ([`spot`]) and moves the border and
//! the bar, or hides them while it is minimised or on another virtual desktop.

use std::cell::Cell;

use snip_geometry::Rect;
use snip_win::WinError;
use tracing::warn;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
    OBJID_WINDOW, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

thread_local! {
    /// The window followed on this thread (0: none).
    static TARGET: Cell<isize> = const { Cell::new(0) };
    /// It moved, resized, was minimised or restored since [`take_changed`] last asked.
    static CHANGED: Cell<bool> = const { Cell::new(false) };
}

/// Where the followed window is now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spot {
    /// On screen, at these bounds (physical pixels, the visible frame).
    At(Rect),
    /// Minimised, or cloaked (on another virtual desktop): the border and bar hide.
    Hidden,
    /// Closed.
    Gone,
}

/// A monitor: its whole rectangle, its work area (without the taskbar) and its scale in
/// percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Screen {
    /// The whole monitor.
    pub monitor: Rect,
    /// The part not covered by the taskbar.
    pub work: Rect,
    /// Its scale, 100 = 96 DPI.
    pub scale_percent: u32,
}

/// Follows one window while it lives; dropping it stops.
pub struct Follow {
    hooks: Vec<HWINEVENTHOOK>,
}

impl Follow {
    /// Starts hearing about `hwnd`'s moves; `None` (and a log line) when Windows refuses
    /// the hook: the border and bar then stay where the window was.
    pub fn start(hwnd: u64) -> Option<Follow> {
        let target = HWND(hwnd as isize as *mut _);
        let mut pid = 0u32;
        // SAFETY: plain call; a window gone meanwhile leaves `pid` 0.
        unsafe { GetWindowThreadProcessId(target, Some(&mut pid)) };
        if pid == 0 {
            warn!("follow: the window is gone");
            return None;
        }
        TARGET.with(|t| t.set(hwnd as isize));
        CHANGED.with(|c| c.set(false));
        let mut hooks = Vec::new();
        for (from, to) in [
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        ] {
            // SAFETY: out of context, so no module; `on_event` lives for the whole program.
            // Only the target's process; the events come to this thread's message loop.
            let hook = unsafe {
                SetWinEventHook(
                    from,
                    to,
                    None,
                    Some(on_event),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if hook.is_invalid() {
                warn!("follow: SetWinEventHook refused; the border stays where it is");
            } else {
                hooks.push(hook);
            }
        }
        if hooks.is_empty() {
            TARGET.with(|t| t.set(0));
            return None;
        }
        Some(Follow { hooks })
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        for hook in self.hooks.drain(..) {
            // SAFETY: a hook set on this thread by `start`, as UnhookWinEvent requires.
            let _ = unsafe { UnhookWinEvent(hook) };
        }
        TARGET.with(|t| t.set(0));
    }
}

/// The hook's callback, on this thread while it handles messages: notes a change of the
/// followed window itself (not of its children or its caret).
unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    let target = TARGET.with(Cell::get);
    if target != 0
        && hwnd.0 as isize == target
        && id_object == OBJID_WINDOW.0
        && id_child == CHILDID_SELF as i32
    {
        CHANGED.with(|c| c.set(true));
    }
}

/// Whether the followed window changed since the last call.
pub fn take_changed() -> bool {
    CHANGED.with(|c| c.replace(false))
}

/// Where the window `hwnd` is now.
pub fn spot(hwnd: u64) -> Spot {
    let h = HWND(hwnd as isize as *mut _);
    // SAFETY: plain queries; an invalid handle answers false.
    if !unsafe { IsWindow(Some(h)) }.as_bool() {
        return Spot::Gone;
    }
    // SAFETY: as above.
    if unsafe { IsIconic(h) }.as_bool() || cloaked(h) {
        return Spot::Hidden;
    }
    bounds(h).map_or(Spot::Gone, Spot::At)
}

fn cloaked(h: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes one DWORD to the pointer, whose size is given.
    let read = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    read.is_ok() && cloaked != 0
}

/// The window's visible frame (without the invisible resize borders), as the recording
/// sees it; the whole window rectangle when DWM cannot say.
fn bounds(h: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes one RECT to the pointer, whose size is
    // given.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_err() {
        // SAFETY: `r` is a valid out pointer.
        unsafe { GetWindowRect(h, &mut r) }.ok()?;
    }
    Some(Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

/// The monitor that holds most of `area` (or the nearest one).
pub fn screen_of(area: Rect) -> Result<Screen, WinError> {
    let r = RECT {
        left: area.left,
        top: area.top,
        right: area.right,
        bottom: area.bottom,
    };
    // SAFETY: `r` is a live local; MONITOR_DEFAULTTONEAREST always gives a monitor.
    let monitor = unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a live MONITORINFO with cbSize set.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let e = windows::core::Error::from_thread();
        return Err(WinError::new("follow: GetMonitorInfoW", e.code().0));
    }
    let (mut dx, mut dy) = (0u32, 0u32);
    // SAFETY: `monitor` came from MonitorFromRect; both pointers are live locals.
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }
        .map_err(|e| WinError::new("follow: GetDpiForMonitor", e.code().0))?;
    let rect = |r: RECT| Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    Ok(Screen {
        monitor: rect(info.rcMonitor),
        work: rect(info.rcWork),
        scale_percent: ((dx * 100 + 48) / 96).clamp(100, 500),
    })
}
