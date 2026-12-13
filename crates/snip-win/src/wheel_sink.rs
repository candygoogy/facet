//! The wheel goes to a capture overlay open without the focus.
//!
//! Over a full-screen game the overlay opens without taking the focus, so the game is not
//! minimised. The game is then still the foreground program, and the wheel reaches it
//! (`WM_MOUSEWHEEL` to its focus window, and raw input or DirectInput): turning it to step
//! a zone zoomed or scrolled the game behind the overlay. While such an overlay is open,
//! [`WheelSink`] runs a low-level mouse hook on a thread of its own: every vertical and
//! horizontal wheel event is swallowed and posted to the overlay's window instead, in the
//! layout of the wheel messages ([`feed_for`]). Every other mouse event goes on untouched.
//!
//! The overlay installs it only while it is open without the focus, and drops it when it
//! takes the focus or closes; dropping it ends the thread, which removes the hook. The
//! hook's callback answers each event at once (a compare, and for a wheel event one
//! `PostMessageW`), never allocates and never waits, well inside `LowLevelHooksTimeout`.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use snip_geometry::Point;
use tracing::{info, warn};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
    PeekMessageW, PostMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WH_MOUSE_LL, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_QUIT, WM_USER,
};

use crate::WinError;

/// The messages the hook posts to the overlay's window, each in the layout of the wheel
/// message it stands for: the wheel delta in the high word of `wParam` (key flags 0), the
/// pointer in screen pixels in `lParam`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WheelMessages {
    /// For `WM_MOUSEWHEEL`.
    pub vertical: u32,
    /// For `WM_MOUSEHWHEEL`.
    pub horizontal: u32,
}

/// What the hook posts for mouse event `event` (a `WM_*` mouse message) with `mouse_data`
/// (`MSLLHOOKSTRUCT::mouseData`, the wheel delta in its high word) at `pt`: the message,
/// `wParam` and `lParam` for the overlay, for a vertical or horizontal wheel event; `None`
/// for any other event, which goes on untouched.
pub(crate) fn feed_for(
    event: u32,
    mouse_data: u32,
    pt: Point,
    messages: WheelMessages,
) -> Option<(u32, usize, isize)> {
    let msg = match event {
        WM_MOUSEWHEEL => messages.vertical,
        WM_MOUSEHWHEEL => messages.horizontal,
        _ => return None,
    };
    let wp = (mouse_data & 0xFFFF_0000) as usize;
    let lp = ((u32::from(pt.y as u16) << 16) | u32::from(pt.x as u16)) as i32 as isize;
    Some((msg, wp, lp))
}

/// The wheel delta of a fed message's `wParam` (as `WM_MOUSEWHEEL`'s).
pub fn wheel_delta(wp: usize) -> i32 {
    i32::from((wp >> 16) as u16 as i16)
}

/// Shared by the hook thread and its owner.
struct Shared {
    /// The hook thread's id once its queue exists; 0 before.
    thread_id: AtomicU32,
    /// The owner dropped the sink: the thread ends, or never installs the hook.
    stop: AtomicBool,
}

/// The wheel hook for one overlay open without the focus. Dropping it ends the hook thread
/// (without waiting for it), which removes the hook.
pub struct WheelSink {
    shared: Arc<Shared>,
}

impl WheelSink {
    /// Starts the hook thread, posting each wheel event to the overlay's window `target` as
    /// `messages` instead of letting it through. Returns at once: the hook is in a moment
    /// later, without the overlay waiting for it.
    pub fn install(target: isize, messages: WheelMessages) -> Result<Self, WinError> {
        let shared = Arc::new(Shared {
            thread_id: AtomicU32::new(0),
            stop: AtomicBool::new(false),
        });
        let theirs = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("snip-wheel-sink".into())
            .spawn(move || hook_thread(&theirs, target, messages))
            .map_err(|_| WinError::failed("wheel sink: start the hook thread"))?;
        Ok(WheelSink { shared })
    }
}

impl Drop for WheelSink {
    fn drop(&mut self) {
        // Either the thread sees `stop` before it installs the hook, or its id is seen here
        // and it gets WM_QUIT (its queue exists before the id is published).
        self.shared.stop.store(true, Ordering::SeqCst);
        let id = self.shared.thread_id.load(Ordering::SeqCst);
        if id != 0 {
            // SAFETY: posting a message to a thread id is safe whatever the thread's state.
            let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
    }
}

thread_local! {
    /// The overlay's window and its messages, on the hook thread while the hook is in.
    static FEED: Cell<Option<(isize, WheelMessages)>> = const { Cell::new(None) };
    /// Wheel events handed to the overlay, and those it could not be given (passed on).
    static FED: Cell<u32> = const { Cell::new(0) };
    static FAILED: Cell<u32> = const { Cell::new(0) };
}

fn hook_thread(shared: &Shared, target: isize, messages: WheelMessages) {
    // Every mouse event on the system waits for this thread's callback while the hook is
    // in, so it must run the moment one comes, even with every core busy (as the keyboard
    // hook's thread). It sleeps in GetMessageW otherwise.
    // SAFETY: the pseudo-handle of this thread.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid. Peeking creates this thread's message queue, so the owner's
    // WM_QUIT finds it once the id below is published.
    let _ = unsafe { PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE) };
    // SAFETY: plain call.
    shared
        .thread_id
        .store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    if shared.stop.load(Ordering::SeqCst) {
        return;
    }
    FEED.set(Some((target, messages)));
    // SAFETY: no module name means this program's own module, which holds `wheel_proc`.
    let hook = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::from_win("GetModuleHandleW", &e))
        .and_then(|module| {
            // SAFETY: `wheel_proc` has the signature a WH_MOUSE_LL hook needs and lives as
            // long as the program.
            unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(wheel_proc), Some(module.into()), 0) }
                .map_err(|e| WinError::from_win("SetWindowsHookExW", &e))
        });
    let hook = match hook {
        Ok(h) => h,
        Err(e) => {
            warn!("wheel sink: no mouse hook ({e}); the wheel reaches the program in front");
            return;
        }
    };
    info!("wheel sink: mouse hook installed");
    // SAFETY: `msg` is valid for each call; the loop ends on WM_QUIT (0) or an error (-1).
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        // SAFETY: `msg` was filled in by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // SAFETY: the hook installed on this thread; fails harmlessly if Windows removed it.
    let _ = unsafe { UnhookWindowsHookEx(hook) };
    FEED.set(None);
    info!(
        fed = FED.get(),
        failed = FAILED.get(),
        "wheel sink: mouse hook removed"
    );
}

unsafe extern "system" fn wheel_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let event = wp.0 as u32;
    if code == HC_ACTION as i32
        && (event == WM_MOUSEWHEEL || event == WM_MOUSEHWHEEL)
        && lp.0 != 0
        && let Some((target, messages)) = FEED.get()
    {
        // SAFETY: for HC_ACTION, lParam points to an MSLLHOOKSTRUCT valid during the call.
        let m = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        let pt = Point {
            x: m.pt.x,
            y: m.pt.y,
        };
        if let Some((msg, fwp, flp)) = feed_for(event, m.mouseData, pt, messages) {
            // SAFETY: posting to a window of this process is allowed from any thread; to one
            // destroyed since, the call fails, and the event goes on as it came.
            let posted = unsafe {
                PostMessageW(Some(HWND(target as *mut _)), msg, WPARAM(fwp), LPARAM(flp))
            }
            .is_ok();
            if posted {
                FED.set(FED.get().wrapping_add(1));
                return LRESULT(1);
            }
            FAILED.set(FAILED.get().wrapping_add(1));
        }
    }
    // SAFETY: hands the hook's own arguments on unchanged.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_XBUTTONDOWN,
    };

    const MESSAGES: WheelMessages = WheelMessages {
        vertical: 0x8000 + 1,
        horizontal: 0x8000 + 2,
    };

    fn data(delta: i16) -> u32 {
        u32::from(delta as u16) << 16
    }

    #[test]
    fn every_wheel_event_goes_to_the_overlay_in_the_wheel_message_layout() {
        let pt = Point { x: -1920, y: 1080 };
        for (event, msg) in [
            (WM_MOUSEWHEEL, MESSAGES.vertical),
            (WM_MOUSEHWHEEL, MESSAGES.horizontal),
        ] {
            for delta in [120, -120, 30, -360, i16::MAX, i16::MIN] {
                // The low word of mouseData is reserved: whatever it holds, the key flags
                // posted are 0.
                let (m, wp, lp) = feed_for(event, data(delta) | 0x1234, pt, MESSAGES).unwrap();
                assert_eq!(m, msg);
                assert_eq!(wheel_delta(wp), i32::from(delta));
                assert_eq!(wp & 0xFFFF, 0);
                assert_eq!(lp as i32 as i16, -1920, "x in the low word");
                assert_eq!((lp as i32 >> 16) as i16, 1080, "y in the high word");
            }
        }
    }

    #[test]
    fn every_other_mouse_event_goes_on_untouched() {
        for event in [
            WM_MOUSEMOVE,
            WM_LBUTTONDOWN,
            WM_LBUTTONUP,
            WM_RBUTTONDOWN,
            WM_MBUTTONDOWN,
            WM_XBUTTONDOWN,
        ] {
            assert_eq!(
                feed_for(event, data(120), Point { x: 5, y: 5 }, MESSAGES),
                None
            );
        }
    }
}
