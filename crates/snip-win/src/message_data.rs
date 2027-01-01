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
    #![allow(clippy::unwrap_used)]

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
    fn nothing_is_read_from_no_address_or_one_that_is_not_there() {
        assert!(read::<RECT>(LPARAM(0)).is_none());
        assert!(read::<RECT>(LPARAM(8)).is_none());
        assert!(read::<RECT>(LPARAM(0x7fff_ffff_0000)).is_none());
        assert!(read::<RECT>(LPARAM(-16)).is_none());
    }

    #[test]
    fn this_process_s_memory_reads_as_it_is() {
        let local = RECT {
            left: 10,
            top: 20,
            right: 30,
            bottom: 40,
        };
        assert_eq!(read::<RECT>(lp(&local)), Some(local));
        assert_eq!(read::<RECT>(lp(&READ_ONLY)), Some(READ_ONLY));
        let heap = Box::new(local);
        assert_eq!(read::<RECT>(lp(&*heap)), Some(local));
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

    /// Windows' own `WM_GETMINMAXINFO` to a window of this thread, never shown: its data is
    /// on this thread's stack, so the size limits are still set.
    #[test]
    fn windows_own_size_limits_message_is_still_written() {
        use std::cell::Cell;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE, WM_GETMINMAXINFO, WNDCLASSW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;

        thread_local! {
            static SEEN: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
        }
        unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if m == WM_GETMINMAXINFO {
                let wrote = update::<MINMAXINFO>(lp, |i| i.ptMinTrackSize.x = 300);
                SEEN.with(|s| {
                    let (all, ok) = s.get();
                    s.set((all + 1, ok + u32::from(wrote)));
                });
                return LRESULT(0);
            }
            // SAFETY: forwarding the message as it came.
            unsafe { DefWindowProcW(h, m, wp, lp) }
        }

        // SAFETY: a class and a window of this test's own, never shown, destroyed at the end.
        unsafe {
            let module = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                lpszClassName: w!("SnipTestMessageData"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0),
                w!("SnipTestMessageData"),
                w!(""),
                WS_OVERLAPPEDWINDOW,
                -32000,
                -32000,
                400,
                300,
                None,
                None,
                Some(module.into()),
                None,
            )
            .unwrap();
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                100,
                100,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let mut now = RECT::default();
            GetWindowRect(hwnd, &mut now).unwrap();
            let _ = DestroyWindow(hwnd);
            let (all, ok) = SEEN.with(Cell::get);
            assert!(all > 0, "Windows sent no WM_GETMINMAXINFO");
            assert_eq!(ok, all, "Windows' own size limits message was refused");
            assert_eq!(
                now.right - now.left,
                300,
                "the least width set through it holds"
            );
        }
    }

    #[test]
    fn a_dpi_change_counts_only_when_both_halves_name_one_dpi() {
        assert_eq!(named_dpi(WPARAM((144 << 16) | 144)), Some(144));
        assert_eq!(named_dpi(WPARAM((96 << 16) | 144)), None);
        assert_eq!(named_dpi(WPARAM(0)), None);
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

    #[test]
    fn a_window_place_needs_a_size_and_no_more_than_a_few_screens() {
        let r = |l, t, rr, b| RECT {
            left: l,
            top: t,
            right: rr,
            bottom: b,
        };
        assert!(plausible(&r(-1920, 0, 0, 1080)));
        assert!(!plausible(&r(10, 10, 10, 50)));
        assert!(!plausible(&r(10, 10, 5, 50)));
        assert!(!plausible(&r(i32::MIN, 0, i32::MAX, 10)));
    }
}
