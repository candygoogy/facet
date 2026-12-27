//! The pointer's shield of a scrolling capture: while Facet scrolls a part, the page must
//! not see the pointer that rests in it.
//!
//! After a pick the pointer usually rests inside the part. A page that sees it there
//! brings up what belongs to a resting pointer, again and again while the page moves under
//! it: a link's address at the window's foot, a tooltip, a row lit up. None of that is the
//! page, and a bubble that shows for as long as the pointer rests would keep the run
//! waiting. So for as long as Facet scrolls, a window of Facet's own lies over the part:
//! as good as invisible, left out of every capture, never activated. Windows gives the
//! pointer's messages to the window under it, so the page hears that the pointer has left
//! and nothing more. The pointer itself is neither moved nor hidden.
//!
//! The user's own wheel turn over it takes the page over, as everywhere: the shield goes
//! at once, the turn is handed on to the window under it (the same message, nothing made
//! up), and the run is told. A mouse button pressed on it does the same, without the
//! press: the next one reaches the page. Either action ends the capture.

use snip_geometry::{Handle, Point, Rect};
use snip_win::WinError;
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW,
    LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, PostMessageW, RegisterClassExW, SW_HIDE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEACTIVATE,
    WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_XBUTTONDOWN, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WindowFromPoint,
};
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("snip.scrollshield");
/// One step of 255 above nothing: the window takes the pointer's messages for certain and
/// shows nothing an eye can see.
const ALPHA: u8 = 1;

/// What a message to the shield means: the user takes the page over, and the message is
/// handed on to what lies under the shield (`true`) or not.
pub(crate) fn takes_over(msg: u32) -> Option<bool> {
    match msg {
        // The user's own turn of the wheel: the page gets it, as if no shield had been there.
        WM_MOUSEWHEEL => Some(true),
        // A press is not handed on: a click made up from one would be Facet's, not the
        // user's. The next one reaches the page.
        WM_MOUSEHWHEEL | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            Some(false)
        }
        _ => None,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum EdgeEvent {
    Down(Point),
    Move(Point),
    Up(Point),
    Lost,
}

enum Input {
    Shield(Box<dyn Fn()>),
    Edge(Handle, Box<dyn Fn(EdgeEvent)>),
}

/// The shield's window. Dropping it closes the window.
///
/// It belongs to the thread that made it, which must run a message loop.
pub(crate) struct ScrollShield {
    hwnd: HWND,
    /// What the window calls when the user takes over; freed after the window is gone.
    on_user: *mut Input,
}

impl ScrollShield {
    /// The shield over `part` (physical pixels on the virtual desktop), hidden. `on_user`
    /// is called on this thread when the user turns the wheel or presses a button on it.
    /// Make it before the run's other windows, so that they lie above it.
    pub(crate) fn new(part: Rect, on_user: impl Fn() + 'static) -> Result<ScrollShield, WinError> {
        Self::make(part, Input::Shield(Box::new(on_user)))
    }

    /// Only a narrow strip at the edge takes pointer presses before Start.
    pub(crate) fn edge(
        part: Rect,
        handle: Handle,
        down: impl Fn(EdgeEvent) + 'static,
    ) -> Result<Self, WinError> {
        Self::make(part, Input::Edge(handle, Box::new(down)))
    }

    pub(crate) fn follow(&self, r: Rect) -> Result<(), WinError> {
        // SAFETY: our own window, left below the bar and never activated.
        unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        }
        .map_err(|e| WinError::new("scroll: move edge", e.code().0))
    }

    fn make(part: Rect, input: Input) -> Result<Self, WinError> {
        // SAFETY: no module name: the handle of this program, which is never freed.
        let module = unsafe { GetModuleHandleW(None) }
            .map_err(|e| WinError::new("scroll shield: GetModuleHandleW", e.code().0))?;
        let instance = HINSTANCE::from(module);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: instance,
            // The pointer keeps its plain look over the part.
            // SAFETY: a stock cursor of Windows' own.
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        // SAFETY: `wc` is complete and its strings are static.
        if unsafe { RegisterClassExW(&wc) } == 0 {
            let e = windows::core::Error::from_thread();
            if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(WinError::new("scroll shield: RegisterClassExW", e.code().0));
            }
        }
        // SAFETY: the class is registered and its strings are static.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                CLASS,
                match input {
                    Input::Shield(_) => w!("Scrolling capture pointer shield"),
                    Input::Edge(..) => w!("Scrolling capture edge"),
                },
                WS_POPUP,
                part.left,
                part.top,
                part.right - part.left,
                part.bottom - part.top,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .map_err(|e| WinError::new("scroll shield: CreateWindowExW", e.code().0))?;
        // SAFETY: our own layered window.
        let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), ALPHA, LWA_ALPHA) };
        // Never in a capture, above all never in the frames of the run itself.
        let _ = snip_win::leave_out_of_captures(hwnd);
        let on_user = Box::into_raw(Box::new(input));
        // SAFETY: our window, on this thread; the box lives until `Drop` has destroyed the
        // window and cleared the slot.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, on_user as isize) };
        Ok(ScrollShield { hwnd, on_user })
    }

    /// Show under the bar without taking the focus.
    pub(crate) fn show(&self) {
        // SAFETY: our own window, on its thread.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }

    /// The window, for tests.
    #[cfg(test)]
    pub(crate) fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for ScrollShield {
    fn drop(&mut self) {
        // SAFETY: our window, on the thread that made it. The slot is cleared first, so no
        // message reads the box after it is freed below; the box came from `Box::into_raw`
        // in `new` and is taken back exactly once.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.on_user));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    // SAFETY: the slot lives until Drop clears it on this thread. The edge callback
    // only posts to the app, so the owner cannot go away during it.
    let input = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Input).as_ref() };
    if let Some(Input::Edge(handle, event)) = input {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowRect, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, SetCursor,
            WM_SETCURSOR,
        };
        if msg == WM_SETCURSOR {
            let id = match handle {
                Handle::N | Handle::S => IDC_SIZENS,
                Handle::E | Handle::W => IDC_SIZEWE,
                Handle::NE | Handle::SW => IDC_SIZENESW,
                _ => IDC_SIZENWSE,
            };
            // SAFETY: Windows' shared cursor.
            unsafe {
                let _ = SetCursor(LoadCursorW(None, id).ok());
            }
            return LRESULT(1);
        }
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
        use windows::Win32::UI::WindowsAndMessaging::{
            WM_CAPTURECHANGED, WM_LBUTTONUP, WM_MOUSEMOVE,
        };
        if msg == WM_CAPTURECHANGED {
            event(EdgeEvent::Lost);
            return LRESULT(0);
        }
        if msg == WM_LBUTTONDOWN
            || (matches!(msg, WM_MOUSEMOVE | WM_LBUTTONUP)
                // SAFETY: query this thread's own capture for the grip's message.
                && unsafe { GetCapture() } == hwnd)
        {
            let mut r = windows::Win32::Foundation::RECT::default();
            // SAFETY: our window and a live output rectangle.
            if unsafe { GetWindowRect(hwnd, &mut r) }.is_ok() {
                let p = crate::win_input::client_point(lp);
                let p = Point {
                    x: r.left + p.x,
                    y: r.top + p.y,
                };
                event(match msg {
                    WM_LBUTTONDOWN => EdgeEvent::Down(p),
                    WM_LBUTTONUP => EdgeEvent::Up(p),
                    _ => EdgeEvent::Move(p),
                });
            }
            // SAFETY: own window, on this thread. Release sends Lost after Up.
            unsafe {
                if msg == WM_LBUTTONDOWN {
                    let _ = SetCapture(hwnd);
                    if GetCapture() != hwnd {
                        event(EdgeEvent::Lost);
                    }
                } else if msg == WM_LBUTTONUP {
                    let _ = ReleaseCapture();
                }
            }
            return LRESULT(0);
        }
        // SAFETY: the window's own arguments.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let Some(hand_on) = takes_over(msg) else {
        // SAFETY: the default handling of our own window's message.
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    };
    // SAFETY: our own window, on its thread.
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    if hand_on {
        // A wheel message carries the pointer's place on the screen. With the shield gone,
        // the window there is the one the turn was meant for.
        let at = POINT {
            x: i32::from((lp.0 & 0xffff) as u16 as i16),
            y: i32::from(((lp.0 >> 16) & 0xffff) as u16 as i16),
        };
        // SAFETY: a plain query, and the user's own message posted on unchanged; a window
        // that is gone makes the post fail.
        unsafe {
            let under = WindowFromPoint(at);
            if !under.is_invalid() && under != hwnd {
                let posted = PostMessageW(Some(under), msg, wp, lp);
                #[cfg(test)]
                tests::HANDED_ON.set(Some((std::time::Instant::now(), under, posted.is_ok())));
                let _ = posted;
            }
        }
    }
    // SAFETY: the slot holds the box made in `new`, or nothing once `Drop` has begun.
    if let Some(Input::Shield(on_user)) = input {
        on_user();
    }
    LRESULT(0)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Instant;
    use windows::Win32::UI::WindowsAndMessaging::{WM_LBUTTONUP, WM_MOUSEMOVE};

    thread_local! {
        /// The last turn a shield on this thread handed on: when, to which window, and
        /// whether Windows took the message.
        pub(crate) static HANDED_ON: Cell<Option<(Instant, HWND, bool)>> = const { Cell::new(None) };
    }

    /// The user's wheel turn takes over and is handed on; a press takes over and is not; a
    /// pointer that only moves or rests changes nothing (and the page never hears of it).
    #[test]
    fn a_wheel_turn_is_handed_on_a_press_is_not_and_a_move_is_nothing() {
        assert_eq!(takes_over(WM_MOUSEWHEEL), Some(true));
        for press in [
            WM_LBUTTONDOWN,
            WM_RBUTTONDOWN,
            WM_MBUTTONDOWN,
            WM_XBUTTONDOWN,
            WM_MOUSEHWHEEL,
        ] {
            assert_eq!(takes_over(press), Some(false));
        }
        assert_eq!(takes_over(WM_MOUSEMOVE), None);
        assert_eq!(takes_over(WM_LBUTTONUP), None);
    }
}
