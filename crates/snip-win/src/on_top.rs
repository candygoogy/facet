//! Keeps the corner card and the "copied" toast (and every other transient window of
//! `snip_render::window::transient`) above other topmost windows while they show.
//!
//! A window that is activated goes to the top of its band. When the overlay closes,
//! Windows gives the foreground back to the window the overlay was opened over; if that
//! one is topmost too (an always-on-top utility, a video player "on top", PowerToys Always
//! On Top, a game overlay) and overlaps the card, it covers the card, which then gets no
//! clicks and times out. So while a card or a toast shows, an out-of-context WinEvent hook
//! hears every change of the foreground window ([`SetWinEventHook`] for
//! `EVENT_SYSTEM_FOREGROUND` with `WINEVENT_OUTOFCONTEXT`: nothing is loaded into another
//! program, the events come to this thread's message loop), and the shown windows go back
//! to the top of the topmost band (`SetWindowPos` with `HWND_TOPMOST` and
//! `SWP_NOACTIVATE`). Only snip's own windows' Z order changes: never the focus, the
//! foreground or another program's windows.
//!
//! Not over snip's own windows (the next capture's overlay takes the foreground while a
//! card may still show), and not over a full-screen program: a game in front stays as it
//! is, as the card does not show over one either ([`raises_over`]). The hook is there only
//! while a card or a toast shows, so nothing wakes snip otherwise.

use std::cell::{Cell, RefCell};

use tracing::{info, warn};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GetForegroundWindow, GetWindowThreadProcessId, HWND_TOPMOST,
    OBJID_WINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos,
    WINEVENT_OUTOFCONTEXT,
};

/// The shown windows kept on top, and the hook while there are any.
#[derive(Debug, Default)]
struct OnTop {
    shown: Vec<isize>,
    hook: Option<HWINEVENTHOOK>,
}

impl OnTop {
    /// `hwnd` shows now; once only.
    fn add(&mut self, hwnd: isize) {
        if !self.shown.contains(&hwnd) {
            self.shown.push(hwnd);
        }
    }

    /// `hwnd` shows now directly under `above`: put before it, so going back on top
    /// (in the list's order, each to the top) leaves it under `above`.
    fn add_under(&mut self, hwnd: isize, above: isize) {
        self.remove(hwnd);
        match self.shown.iter().position(|&h| h == above) {
            Some(i) => self.shown.insert(i, hwnd),
            None => self.shown.push(hwnd),
        }
    }

    /// `hwnd` is hidden or gone.
    fn remove(&mut self, hwnd: isize) {
        self.shown.retain(|&h| h != hwnd);
    }

    /// Whether the hook should be there: some window shows.
    fn wants_hook(&self) -> bool {
        !self.shown.is_empty()
    }
}

thread_local! {
    static ON_TOP: RefCell<OnTop> = RefCell::default();
    /// Whether a window belongs to snip ([`of_this_process`]; a test replaces it).
    static OURS: Cell<fn(isize) -> bool> = const { Cell::new(of_this_process) };
}

/// Whether the shown windows go back on top when `foreground` (0 for none) has become the
/// foreground window: not without one, not over one of snip's own (`ours`), and not over
/// a full-screen program (`full_screen`, a game or a browser in F11). `ours` and
/// `full_screen` are asked only when needed, in that order: the second asks Windows
/// several things.
fn raises_over(
    foreground: isize,
    ours: impl FnOnce(isize) -> bool,
    full_screen: impl FnOnce() -> bool,
) -> bool {
    foreground != 0 && !ours(foreground) && !full_screen()
}

/// `hwnd`, a transient window of this thread, shows now: it is kept on top until
/// [`hidden`]. Its own show already put it at the top of the topmost band.
pub fn shown(hwnd: HWND) {
    ON_TOP.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            s.add(hwnd.0 as isize);
            sync(&mut s);
        }
    });
}

/// `hwnd`, a transient window of this thread, shows now directly under `above`, another
/// one shown: both are kept on top, `hwnd` still under `above`, until [`hidden`].
pub fn shown_under(hwnd: HWND, above: HWND) {
    ON_TOP.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            s.add_under(hwnd.0 as isize, above.0 as isize);
            sync(&mut s);
        }
    });
}

/// `hwnd` is hidden or destroyed: no longer kept on top.
pub fn hidden(hwnd: HWND) {
    ON_TOP.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            s.remove(hwnd.0 as isize);
            sync(&mut s);
        }
    });
}

/// Sets the hook when a window shows and there is none; removes it when none shows.
fn sync(s: &mut OnTop) {
    match (s.wants_hook(), s.hook) {
        (true, None) => {
            // SAFETY: out of context, so no module; `on_event` lives for the whole program.
            // Every process and thread: the foreground change to watch for is another
            // program's window. The events come to this thread, which runs a message loop.
            let hook = unsafe {
                SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    None,
                    Some(on_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                )
            };
            if hook.is_invalid() {
                warn!("transient: no foreground hook; a topmost window may cover the card");
            } else {
                s.hook = Some(hook);
            }
        }
        (false, Some(hook)) => {
            // SAFETY: the hook set above, on this thread, as UnhookWinEvent requires.
            let _ = unsafe { UnhookWinEvent(hook) };
            s.hook = None;
        }
        _ => {}
    }
}

/// The hook's callback, on this thread while it handles messages.
unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND && id_object == OBJID_WINDOW.0 {
        foreground_changed();
    }
}

/// The foreground window changed: the shown windows go back on top if [`raises_over`]
/// says so. It reads the foreground window now, not the event's: a later change brings an
/// event of its own.
fn foreground_changed() {
    let windows = ON_TOP.with(|s| s.try_borrow().map(|s| s.shown.clone()).unwrap_or_default());
    if windows.is_empty() {
        return;
    }
    // SAFETY: plain call.
    let foreground = unsafe { GetForegroundWindow() }.0 as isize;
    let ours = OURS.with(Cell::get);
    if !raises_over(foreground, ours, || {
        crate::full_screen_game_monitor().is_full_screen_app()
    }) {
        return;
    }
    for &hwnd in &windows {
        raise(HWND(hwnd as *mut _));
    }
    info!(
        windows = windows.len(),
        "transient: back on top after a foreground change"
    );
}

/// Puts `hwnd`, our own window, at the top of the topmost band, without activating it,
/// moving it or changing its size.
fn raise(hwnd: HWND) {
    // SAFETY: our window, on this thread; plain values.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
    };
}

/// Whether `hwnd` belongs to this process.
fn of_this_process(hwnd: isize) -> bool {
    let mut pid = 0;
    // SAFETY: plain calls; an invalid window handle leaves `pid` 0.
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
        pid != 0 && pid == GetCurrentProcessId()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const OTHER: isize = 0x1234;

    #[test]
    fn raises_over_another_programs_window_but_not_ours_a_game_or_none() {
        // Another program's window took the foreground (the overlay closed and Windows gave
        // it back): the card and the toast go back on top.
        assert!(raises_over(OTHER, |_| false, || false));
        // The next capture's overlay, or an editor: snip's own windows stay above the card.
        assert!(!raises_over(OTHER, |_| true, || panic!("not asked")));
        // A full-screen game or a browser in F11 stays undisturbed.
        assert!(!raises_over(OTHER, |_| false, || true));
        // No foreground window (a switch under way): nothing to cover the card.
        assert!(!raises_over(
            0,
            |_| panic!("not asked"),
            || panic!("not asked")
        ));
    }

    #[test]
    fn the_hook_is_wanted_only_while_a_window_shows() {
        let mut s = OnTop::default();
        assert!(!s.wants_hook());
        s.add(1);
        // The same window shown again (a toast replaced by the next) counts once.
        s.add(1);
        s.add(2);
        assert!(s.wants_hook());
        s.remove(1);
        assert!(s.wants_hook());
        assert_eq!(s.shown, vec![2]);
        s.remove(2);
        // Removing one not shown changes nothing.
        s.remove(3);
        assert!(!s.wants_hook());
    }

    /// A window shown under another is raised before it, so it stays under; shown under a
    /// window not kept on top, it goes last, as a plain show.
    #[test]
    fn a_window_shown_under_another_stays_under_it_when_raised() {
        let mut s = OnTop::default();
        s.add(1);
        s.add(7);
        s.add_under(2, 1);
        assert_eq!(s.shown, vec![2, 1, 7]);
        // The roles swapped: the old window goes, then the next change puts it under.
        s.remove(1);
        s.add_under(1, 2);
        assert_eq!(s.shown, vec![1, 2, 7]);
        s.add_under(3, 9);
        assert_eq!(s.shown, vec![1, 2, 7, 3]);
    }

    /// Whether `a` is above `b` in the Z order.
    fn is_above(a: HWND, b: HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDNEXT, GetWindow};
        let mut next = a;
        // SAFETY: plain calls on window handles; a null one ends the walk.
        while let Ok(h) = unsafe { GetWindow(next, GW_HWNDNEXT) } {
            if h == b {
                return true;
            }
            next = h;
        }
        false
    }

    unsafe extern "system" fn plain_proc(
        hwnd: HWND,
        msg: u32,
        wp: windows::Win32::Foundation::WPARAM,
        lp: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        // SAFETY: the default handling, with the message's own arguments.
        unsafe { windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// A transient window shows; then a topmost window of another "program" (the test's
    /// own, which the hook is told is not snip's) takes the foreground, as the window the
    /// overlay was opened over does when the overlay closes. Activating it puts it above
    /// the card; the hook puts the card back on top, still without the foreground. The
    /// card is a plain topmost popup that is never activated, shown as
    /// `snip_render::window::transient::show` shows one (that crate builds on this one).
    #[test]
    #[ignore = "desktop: shows two windows and moves the foreground; run with --ignored when the user is away"]
    fn the_card_goes_back_above_a_topmost_window_given_the_foreground() {
        use snip_geometry::Rect;
        use windows::Win32::Foundation::HINSTANCE;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            RegisterClassExW, SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, WNDCLASSEXW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::w;

        crate::set_dpi_awareness().unwrap();
        OURS.with(|o| o.set(|_| false));
        let rect = Rect {
            left: 200,
            top: 200,
            right: 520,
            bottom: 380,
        };
        // SAFETY: no module name: this program's handle. The class's strings are static.
        let instance = HINSTANCE::from(unsafe { GetModuleHandleW(None) }.unwrap());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(plain_proc),
            hInstance: instance,
            lpszClassName: w!("snip.test.topmost"),
            ..Default::default()
        };
        // SAFETY: as above. Registered once per test process.
        unsafe { RegisterClassExW(&wc) };
        // SAFETY: the class is registered; a topmost popup that is never activated, as a
        // card is.
        let card = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("snip.test.topmost"),
                w!("test card"),
                WS_POPUP,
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
        .unwrap();
        // SAFETY: our window, on this thread; shown without taking the focus.
        let _ = unsafe { ShowWindow(card, SW_SHOWNOACTIVATE) };
        shown(card);
        // SAFETY: the class is registered; a plain visible topmost popup over the card.
        let other = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("snip.test.topmost"),
                w!("test topmost window"),
                WS_POPUP | WS_VISIBLE,
                rect.left + 40,
                rect.top + 40,
                400,
                300,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .unwrap();
        assert!(crate::take_foreground(other.0 as isize));
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        let mut msg = MSG::default();
        while !is_above(card, other) && std::time::Instant::now() < deadline {
            // SAFETY: `msg` is a live local; this thread's own messages (and the hook's
            // events, delivered while they are read).
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let above = is_above(card, other);
        // SAFETY: plain call.
        let foreground = unsafe { GetForegroundWindow() };
        hidden(card);
        // SAFETY: our own windows, made on this thread.
        unsafe {
            let _ = DestroyWindow(other);
            let _ = DestroyWindow(card);
        }
        assert!(
            above,
            "the topmost window given the foreground covers the card"
        );
        assert_eq!(foreground, other, "the card took the foreground");
        ON_TOP.with(|s| assert!(s.borrow().hook.is_none()));
    }
}
