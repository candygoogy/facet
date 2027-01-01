//! The data a window message's `lParam` points to, read and written only where the memory is
//! sure to be what Windows put there.
//!
//! A message such as `WM_GETMINMAXINFO` or `WM_DPICHANGED` carries an address, and any program
//! on the same desktop can send or post one with a number of its own choosing. Windows hands
//! the real ones to the window procedure from the thread's own stack (the data of a call from
//! the system to a window is copied there), so:
//!
//! - [`update`] writes only into memory on this thread's stack that is committed and writable,
//!   at the struct's own alignment; anything else is left alone.
//! - [`read`] reads only committed, readable memory of this process, so a made-up address
//!   cannot end the program.
//! - [`dpi_change`] takes `WM_DPICHANGED`'s rectangle only when it is readable and could be a
//!   window's place on a screen; the scale, which is in the message itself, counts either way.

use snip_geometry::Point;
use std::mem::{align_of, size_of};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect, ScreenToClient};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY, VirtualQuery,
};
use windows::Win32::System::Threading::GetCurrentThreadStackLimits;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// Asks Windows for a `WM_MOUSELEAVE` once the pointer leaves the window (at once, when it
/// is not the window under the pointer).
pub fn track_leave(hwnd: HWND) -> bool {
    let mut track = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: `track` is a live, complete TRACKMOUSEEVENT for our window.
    unsafe { TrackMouseEvent(&mut track) }.is_ok()
}

/// The point in a mouse message's `lp`, as signed 16-bit values: client coordinates, or
/// screen ones for `WM_MOUSEWHEEL`.
#[inline]
pub fn client_point(lp: LPARAM) -> Point {
    Point {
        x: i32::from((lp.0 & 0xffff) as u16 as i16),
        y: i32::from(((lp.0 >> 16) & 0xffff) as u16 as i16),
    }
}

/// The pointer on the virtual desktop now; `None` when it cannot be read.
pub fn cursor_pos() -> Option<Point> {
    let mut p = POINT::default();
    // SAFETY: `p` is a live local.
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some(Point { x: p.x, y: p.y })
}

/// The current pointer in client coordinates. Keep the point if conversion fails.
pub fn client_cursor_pos(hwnd: HWND) -> Option<Point> {
    let Point { x, y } = cursor_pos()?;
    let mut p = POINT { x, y };
    // SAFETY: `p` is a live local.
    let _ = unsafe { ScreenToClient(hwnd, &mut p) };
    Some(Point { x: p.x, y: p.y })
}

/// Whether the pointer is inside the window, including its non-client area.
pub fn pointer_in(hwnd: HWND) -> bool {
    cursor_pos().is_some_and(|p| crate::window_rect(hwnd).is_some_and(|r| r.contains(p)))
}

/// What the memory must allow.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Access {
    Read,
    Write,
}

/// Whether a page with protection `protect` allows `access`.
fn allows(protect: u32, access: Access) -> bool {
    if protect & (PAGE_GUARD.0 | PAGE_NOACCESS.0) != 0 {
        return false;
    }
    let base = protect & 0xff;
    let writable = [
        PAGE_READWRITE.0,
        PAGE_WRITECOPY.0,
        PAGE_EXECUTE_READWRITE.0,
        PAGE_EXECUTE_WRITECOPY.0,
    ];
    match access {
        Access::Write => writable.contains(&base),
        Access::Read => {
            writable.contains(&base) || [PAGE_READONLY.0, PAGE_EXECUTE_READ.0].contains(&base)
        }
    }
}

/// Whether all `len` bytes from `addr` are committed memory of this process allowing `access`.
fn usable(addr: usize, len: usize, access: Access) -> bool {
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    if addr == 0 || len == 0 {
        return false;
    }
    let mut at = addr;
    while at < end {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: VirtualQuery only describes the region holding `at`; it reads nothing there.
        let got = unsafe {
            VirtualQuery(
                Some(at as *const _),
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 || info.State != MEM_COMMIT || !allows(info.Protect.0, access) {
            return false;
        }
        let Some(next) = (info.BaseAddress as usize).checked_add(info.RegionSize) else {
            return false;
        };
        if next <= at {
            return false;
        }
        at = next;
    }
    true
}

/// Whether all `len` bytes from `addr` lie in this thread's stack.
fn on_this_stack(addr: usize, len: usize) -> bool {
    let (mut low, mut high) = (0usize, 0usize);
    // SAFETY: two plain out values for this thread's own limits.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    addr.checked_add(len)
        .is_some_and(|end| addr >= low && end <= high)
}

/// A copy of the `T` at `lp`, or `None` when `lp` is not committed, readable memory of this
/// process. The value may still be any bytes: check it before use.
pub fn read<T: Copy>(lp: LPARAM) -> Option<T> {
    let addr = lp.0 as usize;
    if !usable(addr, size_of::<T>(), Access::Read) {
        return None;
    }
    // SAFETY: the whole range was just found committed and readable in this process;
    // `read_unaligned` needs no alignment, and `T: Copy` holds plain data.
    Some(unsafe { (addr as *const T).read_unaligned() })
}

/// Hands the `T` at `lp` to `change` and writes the result back, only when `lp` is aligned
/// for `T` and the whole `T` lies on this thread's stack in committed, writable memory: where
/// Windows puts the data of a message it sends to the window itself. Whether it was written.
pub fn update<T: Copy>(lp: LPARAM, change: impl FnOnce(&mut T)) -> bool {
    let addr = lp.0 as usize;
    if !addr.is_multiple_of(align_of::<T>())
        || !on_this_stack(addr, size_of::<T>())
        || !usable(addr, size_of::<T>(), Access::Write)
    {
        return false;
    }
    let ptr = addr as *mut T;
    // SAFETY: aligned, on this thread's stack, committed and writable, as just checked.
    let mut value = unsafe { ptr.read() };
    change(&mut value);
    // SAFETY: as above.
    unsafe { ptr.write(value) };
    true
}

/// The DPI a `WM_DPICHANGED` names, when both halves of `wp` agree.
fn named_dpi(wp: WPARAM) -> Option<u32> {
    let x = (wp.0 & 0xffff) as u32;
    let y = ((wp.0 >> 16) & 0xffff) as u32;
    (x == y && x != 0).then_some(x)
}

/// Whether `r` could be a window's place: some width and height, no more than a few screens.
fn plausible(r: &RECT) -> bool {
    const MOST: i64 = 1 << 16;
    let w = i64::from(r.right) - i64::from(r.left);
    let h = i64::from(r.bottom) - i64::from(r.top);
    w > 0 && h > 0 && w <= MOST && h <= MOST
}

/// What a `WM_DPICHANGED` says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DpiChange {
    /// The window's new scale, percent, within what Windows offers (100 to 500).
    pub scale: u32,
    /// The place Windows suggests. `None` when it cannot be used (not readable memory of this
    /// process, of no size, on no screen): the window then stays where it is.
    pub place: Option<RECT>,
}

/// Reads a `WM_DPICHANGED`; `None` when it names no single DPI, so nothing about the window
/// should change.
pub fn dpi_change(wp: WPARAM, lp: LPARAM) -> Option<DpiChange> {
    let dpi = named_dpi(wp)?;
    let on_a_screen = |r: &RECT| {
        // SAFETY: `r` is a local RECT; the call only reads it.
        !unsafe { MonitorFromRect(r, MONITOR_DEFAULTTONULL) }.is_invalid()
    };
    let place = read::<RECT>(lp).filter(plausible).filter(on_a_screen);
    if place.is_none() {
        tracing::warn!(
            dpi,
            "WM_DPICHANGED without a usable rectangle: the window stays"
        );
    }
    Some(DpiChange {
        scale: ((dpi * 100 + 48) / 96).clamp(100, 500),
        place,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, MINMAXINFO};

    static READ_ONLY: RECT = RECT {
        left: 1,
        top: 2,
        right: 3,
        bottom: 4,
    };

    fn lp<T>(p: *const T) -> LPARAM {
        LPARAM(p as isize)
    }

    #[test]
    fn only_this_thread_s_stack_is_written() {
        let mut local = MINMAXINFO::default();
        assert!(update::<MINMAXINFO>(lp(&local), |m| m.ptMinTrackSize.x = 7));
        assert_eq!(local.ptMinTrackSize.x, 7);
        local.ptMinTrackSize.x = 0;

        // Heap, read-only data, nothing, unaligned and another thread's stack: untouched.
        let heap = Box::new(MINMAXINFO::default());
        assert!(!update::<MINMAXINFO>(lp(&*heap), |m| m.ptMinTrackSize.x = 7));
        assert_eq!(heap.ptMinTrackSize.x, 0);
        assert!(!update::<RECT>(lp(&READ_ONLY), |r| r.left = 9));
        assert!(!update::<MINMAXINFO>(LPARAM(0), |m| m.ptMinTrackSize.x = 7));
        assert!(!update::<MINMAXINFO>(LPARAM(0x7fff_ffff_0000), |m| m
            .ptMinTrackSize
            .x =
            7));
        let unaligned = (&raw const local) as isize + 1;
        assert!(!update::<MINMAXINFO>(LPARAM(unaligned), |m| m
            .ptMinTrackSize
            .x = 7));
        assert_eq!(local.ptMinTrackSize.x, 0);

        let addr = lp(&local);
        let wrote =
            std::thread::spawn(move || update::<MINMAXINFO>(addr, |m| m.ptMinTrackSize.x = 7))
                .join()
                .unwrap();
        assert!(!wrote);
        assert_eq!(local.ptMinTrackSize.x, 0);
    }

    #[test]
    fn a_dpi_change_moves_the_window_only_onto_a_screen_and_always_names_its_scale() {
        let r = |l, t, rr, b| RECT {
            left: l,
            top: t,
            right: rr,
            bottom: b,
        };
        let wp = WPARAM((144 << 16) | 144);
        // The primary screen always holds (0, 0).
        let on_screen = r(0, 0, 400, 300);
        let change = |place| Some(DpiChange { scale: 150, place });
        assert_eq!(dpi_change(wp, lp(&on_screen)), change(Some(on_screen)));
        assert_eq!(dpi_change(WPARAM((96 << 16) | 144), lp(&on_screen)), None);
        assert_eq!(dpi_change(wp, LPARAM(0)), change(None));
        assert_eq!(dpi_change(wp, LPARAM(8)), change(None));
        assert_eq!(dpi_change(wp, LPARAM(0x7fff_ffff_0000)), change(None));
        let nowhere = r(-1_000_000, -1_000_000, -999_000, -999_000);
        assert_eq!(dpi_change(wp, lp(&nowhere)), change(None));
        let empty = r(0, 0, 0, 300);
        assert_eq!(dpi_change(wp, lp(&empty)), change(None));
    }
}
