//! When the user leaves the PC: the session locks or is disconnected, the PC goes to sleep
//! or the display turns off. What each of Windows' messages means ([`away_reason`]), whether
//! the session is locked now ([`session_lock`]), and a hidden window for a program that
//! has none to hear them with ([`AwayWatch`]).

use std::cell::RefCell;
use std::mem::{offset_of, size_of};
use std::time::Duration;

use tracing::{info, warn};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Power::{
    HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification,
    UnregisterPowerSettingNotification,
};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK,
    WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSRegisterSessionNotification,
    WTSSessionInfoEx, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::SystemServices::GUID_SESSION_DISPLAY_STATUS;
use windows::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, KillTimer, PBT_APMSUSPEND,
    PBT_POWERSETTINGCHANGE, SetTimer, WM_POWERBROADCAST, WM_TIMER, WM_WTSSESSION_CHANGE,
    WTS_CONSOLE_DISCONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
};

use crate::WinError;
use crate::system::{create_window, wide};

/// How the user left the PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Away {
    /// The session locked (`WTS_SESSION_LOCK`).
    Locked,
    /// The session was disconnected (`WTS_CONSOLE_DISCONNECT`, `WTS_REMOTE_DISCONNECT`).
    Disconnected,
    /// The PC is going to sleep (`PBT_APMSUSPEND`).
    Suspending,
    /// The display turned off (`GUID_SESSION_DISPLAY_STATUS`).
    DisplayOff,
}

/// What a hidden window's message `msg` with `wparam` says about the user leaving, `display`
/// being the session display's state a `PBT_POWERSETTINGCHANGE` carries
/// ([`session_display_state`]). `None` for every other notice, unlock and resume included.
pub fn away_reason(msg: u32, wparam: usize, display: Option<u32>) -> Option<Away> {
    /// `PowerMonitorOff` of `MONITOR_DISPLAY_STATE` (1 is on, 2 dimmed).
    const DISPLAY_OFF: u32 = 0;
    let event = u32::try_from(wparam).ok()?;
    match (msg, event) {
        (WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK) => Some(Away::Locked),
        (WM_WTSSESSION_CHANGE, WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT) => {
            Some(Away::Disconnected)
        }
        (WM_POWERBROADCAST, PBT_APMSUSPEND) => Some(Away::Suspending),
        (WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE) if display == Some(DISPLAY_OFF) => {
            Some(Away::DisplayOff)
        }
        _ => None,
    }
}

/// The session display's state a `PBT_POWERSETTINGCHANGE` notice's `lp` carries; `None`
/// for any other power setting, or no setting. Read only from memory that is there, so a
/// made-up notice cannot end the program.
pub fn session_display_state(lp: LPARAM) -> Option<u32> {
    let setting = crate::message_data::read::<POWERBROADCAST_SETTING>(lp)?;
    if setting.PowerSetting != GUID_SESSION_DISPLAY_STATUS
        || (setting.DataLength as usize) < size_of::<u32>()
    {
        return None;
    }
    // The setting's DWORD starts at `Data`, the struct's one-byte array.
    let data =
        lp.0.checked_add(offset_of!(POWERBROADCAST_SETTING, Data) as isize)?;
    crate::message_data::read::<u32>(LPARAM(data))
}

/// Whether this session is locked, as Windows reports it now. False when it cannot tell.
pub fn session_is_locked() -> bool {
    session_lock() == Some(true)
}

/// Whether this session is locked, as Windows reports it now; `None` when it cannot tell.
pub fn session_lock() -> Option<bool> {
    let mut buffer = windows::core::PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: the out-pointers are live locals; on success Windows allocates `buffer`,
    // freed below with WTSFreeMemory and not used after.
    let asked = unsafe {
        WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buffer,
            &mut bytes,
        )
    };
    if asked.is_err() || buffer.is_null() {
        return None;
    }
    let locked = if (bytes as usize) >= size_of::<WTSINFOEXW>() {
        // SAFETY: Windows filled at least a WTSINFOEXW at `buffer` for WTSSessionInfoEx, and
        // the allocation is suitably aligned for it.
        let info = unsafe { &*(buffer.0 as *const WTSINFOEXW) };
        (info.Level == 1)
            // SAFETY: level 1 is the only level, and its union member is WTSInfoExLevel1,
            // read only after the level is checked.
            .then(|| locked_from_flags(unsafe { info.Data.WTSInfoExLevel1.SessionFlags }))
            .flatten()
    } else {
        None
    };
    // SAFETY: `buffer` came from WTSQuerySessionInformationW and is freed once.
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    locked
}

/// `SessionFlags` of WTSINFOEX_LEVEL1_W: locked, unlocked, or `None` for any other value
/// (WTS_SESSIONSTATE_UNKNOWN).
fn locked_from_flags(flags: i32) -> Option<bool> {
    match flags as u32 {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

/// Asks Windows for lock, unlock and disconnect notices (`WM_WTSSESSION_CHANGE`) to `hwnd`,
/// this thread's own window. It can fail for a while after Windows has started, until
/// Remote Desktop Services runs: try again after [`session_notice_retry`].
pub fn register_session_notices(hwnd: HWND) -> Result<(), WinError> {
    // SAFETY: the caller's own window; a bad one fails.
    unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }
        .map_err(|e| WinError::from_win("WTSRegisterSessionNotification", &e))
}

/// How long to wait before registering for session notices again, after `failed` tries:
/// 1 s, doubling, at most a minute.
pub fn session_notice_retry(failed: u32) -> Duration {
    const LONGEST: u64 = 60;
    Duration::from_secs(
        1u64.checked_shl(failed.saturating_sub(1))
            .unwrap_or(LONGEST),
    )
    .min(Duration::from_secs(LONGEST))
}

/// The timer that registers for session notices again.
const RETRY_TIMER: usize = 1;
const CLASS: &str = "facet-away-watch";

/// The watch of this thread's hidden window.
struct Watch {
    on_away: Box<dyn Fn(Away)>,
    /// Tries to register for session notices that failed.
    failed: u32,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

/// Tells a program without a window of its own when the user leaves: a hidden top-level
/// window that never shows (a message-only one gets no power broadcasts), on the calling
/// thread, whose message loop runs it. One per thread. Dropping it, on the same thread,
/// ends it.
pub struct AwayWatch {
    hwnd: HWND,
    display: Option<HPOWERNOTIFY>,
}

impl AwayWatch {
    /// Starts watching: `on_away` runs on this thread, inside its message loop, each time
    /// the user leaves, and before this returns when the session is locked now.
    pub fn start(on_away: impl Fn(Away) + 'static) -> Result<AwayWatch, WinError> {
        // SAFETY: The session class always uses this static procedure and thread-local state.
        let hwnd = unsafe { create_window(&wide(CLASS), Some(away_proc), false) }?;
        WATCH.set(Some(Watch {
            on_away: Box::new(on_away),
            failed: 0,
        }));
        register(hwnd);
        // SAFETY: our own window, on this thread; the GUID is a static the call only reads.
        // Unregistered before the window is destroyed.
        let display = unsafe {
            RegisterPowerSettingNotification(
                HANDLE(hwnd.0),
                &GUID_SESSION_DISPLAY_STATUS,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        }
        .inspect_err(|e| warn!("away: no display notices ({e})"))
        .ok();
        Ok(AwayWatch { hwnd, display })
    }

    /// The hidden window, as a number, for tests that send it Windows' notices.
    #[cfg(any(test, feature = "test-support"))]
    pub fn window(&self) -> isize {
        self.hwnd.0 as isize
    }
}

impl Drop for AwayWatch {
    fn drop(&mut self) {
        // SAFETY: our own window; unregistering one that never registered fails harmlessly.
        let _ = unsafe { WTSUnRegisterSessionNotification(self.hwnd) };
        if let Some(h) = self.display.take() {
            // SAFETY: the handle `RegisterPowerSettingNotification` gave, unregistered once.
            let _ = unsafe { UnregisterPowerSettingNotification(h) };
        }
        // SAFETY: our own window, destroyed once.
        let _ = unsafe { DestroyWindow(self.hwnd) };
        WATCH.set(None);
    }
}

/// Registers for session notices, then reads the lock state, in that order: a lock between
/// the two comes as a notice. A failure is tried again on a timer.
fn register(hwnd: HWND) {
    let registered = register_session_notices(hwnd);
    let wait = WATCH.with_borrow_mut(|w| {
        let w = w.as_mut()?;
        match &registered {
            Ok(()) => {
                if w.failed > 0 {
                    info!(failed = w.failed, "away: session notices come now");
                }
                None
            }
            Err(e) => {
                if w.failed == 0 {
                    warn!("away: no session notices yet ({e}); trying again");
                }
                w.failed = w.failed.saturating_add(1);
                Some(session_notice_retry(w.failed))
            }
        }
    });
    // SAFETY: this thread's window; no callback, so WM_TIMER comes to it.
    unsafe {
        match wait {
            Some(d) => {
                SetTimer(Some(hwnd), RETRY_TIMER, d.as_millis() as u32, None);
            }
            None => {
                let _ = KillTimer(Some(hwnd), RETRY_TIMER);
            }
        }
    }
    if session_is_locked() {
        tell(Away::Locked);
    }
}

fn tell(away: Away) {
    WATCH.with(|cell| {
        if let Ok(w) = cell.try_borrow()
            && let Some(w) = w.as_ref()
        {
            (w.on_away)(away);
        }
    });
}

unsafe extern "system" fn away_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == RETRY_TIMER => {
            register(hwnd);
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE | WM_POWERBROADCAST => {
            if let Some(away) = away_reason(msg, wp.0, session_display_state(lp)) {
                tell(away);
            }
            // SAFETY: the default handling with the message's own arguments (TRUE for
            // WM_POWERBROADCAST).
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        // SAFETY: the default handling with the message's own arguments.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::rc::Rc;

    use windows::Win32::UI::WindowsAndMessaging::{
        IsWindowVisible, PBT_APMRESUMEAUTOMATIC, SendMessageW, WTS_SESSION_UNLOCK,
    };

    use super::*;

    /// A snip started on the lock screen must know it is locked, or its self-test key wakes
    /// the display every 30 s (2026-11-26). Windows reports the state in `SessionFlags`.
    #[test]
    fn session_flags_tell_locked_from_unlocked() {
        assert_eq!(locked_from_flags(WTS_SESSIONSTATE_LOCK as i32), Some(true));
        assert_eq!(
            locked_from_flags(WTS_SESSIONSTATE_UNLOCK as i32),
            Some(false)
        );
        // WTS_SESSIONSTATE_UNKNOWN: each caller decides what that counts as.
        assert_eq!(locked_from_flags(-1), None);
    }

    /// The notices reach the watch's own hidden window as Windows sends them.
    #[test]
    fn the_hidden_window_hears_lock_disconnect_and_sleep_only() {
        let heard = Rc::new(RefCell::new(Vec::new()));
        let ours = Rc::clone(&heard);
        let watch = AwayWatch::start(move |a| ours.borrow_mut().push(a)).unwrap();
        let hwnd = HWND(watch.window() as *mut _);
        // SAFETY: a plain query of our own window.
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        // The session running the test may be locked.
        heard.borrow_mut().clear();
        for (msg, event) in [
            (WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK),
            (WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK),
            (WM_WTSSESSION_CHANGE, WTS_REMOTE_DISCONNECT),
            (WM_POWERBROADCAST, PBT_APMSUSPEND),
            (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
            (WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE),
        ] {
            // SAFETY: our own window on this thread; no pointer is passed.
            unsafe { SendMessageW(hwnd, msg, Some(WPARAM(event as usize)), None) };
        }
        assert_eq!(
            *heard.borrow(),
            [Away::Locked, Away::Disconnected, Away::Suspending]
        );
    }

    #[test]
    fn registering_again_waits_longer_each_time_up_to_a_minute() {
        let waits: Vec<u64> = [1, 2, 3, 6, 7, 64, u32::MAX]
            .map(|n| session_notice_retry(n).as_secs())
            .into();
        assert_eq!(waits, [1, 2, 4, 32, 60, 60, 60]);
    }
}
