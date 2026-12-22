//! Keeps the keyboard hook alive .
//!
//! Every 30 s it injects a tagged self-test key and re-installs the hook when the hook has
//! not seen it within 2 s. Only when someone has used the PC since the last time, by
//! Windows' last-input time, and the hook has seen no key: other keys prove it alive, and
//! Windows counts the injected key as input, so one sent to an unused PC every 30 s kept the
//! display on for good (2026-12-22). It also re-installs the hook on every unlock, resume
//! from sleep and display change without waiting for a self-test, but never merely to be
//! safe: that puts it in front of hooks installed later, such as the settings window's
//! [`KeyCapture`](super::KeyCapture), which must run first. No self-test runs while the
//! session is locked, another desktop has the input, an elevated window has the focus, or a
//! full-screen app is in front: injected input cannot reach the hook then or would needlessly
//! hit a game / anti-cheat. Nor while a modifier key is held, so a self-test never lands
//! between the user's Win down and Win up.

use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK, WTSFreeMemory, WTSINFOEXW,
    WTSQuerySessionInformationW, WTSRegisterSessionNotification, WTSSessionInfoEx,
    WTSUnRegisterSessionNotification,
};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetLastInputInfo, LASTINPUTINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetForegroundWindow, GetWindowThreadProcessId, KillTimer,
    PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PostMessageW, PostQuitMessage, SetTimer,
    WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_POWERBROADCAST, WM_TIMER, WM_WTSSESSION_CHANGE,
    WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

use super::hook::{HookShared, KeyboardHook, SELFTEST_TAG, send_tagged_key};
use super::machine::{DUMMY_VK, is_modifier};
use crate::system::{create_window, run_message_loop, wide};
use crate::{desktop_is_interactive, full_screen_game_monitor, lock};

const SELFTEST_EVERY_MS: u32 = 30_000;
const SELFTEST_WAIT_MS: u32 = 2_000;
const TIMER_SELFTEST: usize = 1;
const TIMER_CHECK: usize = 2;
const CLASS: &str = "snip-watchdog";

/// Watches the keyboard hook. Dropping it stops watching.
pub struct Watchdog {
    window: isize,
    thread: Option<JoinHandle<()>>,
}

/// The watchdog's state, kept on its thread.
struct Dog {
    hook: Arc<Mutex<KeyboardHook>>,
    shared: Arc<HookShared>,
    on_reinstall: Box<dyn Fn() + Send>,
    locked: bool,
    /// `WTSRegisterSessionNotification` succeeded, so `WTS_SESSION_UNLOCK` will arrive when
    /// the session unlocks and the 30 s timer can be stopped while locked.
    session_notices: bool,
    selftest: Selftest,
}

impl Dog {
    fn restart_selftest(&mut self) {
        let events = self.shared.events_seen.load(Ordering::Relaxed);
        self.selftest.restart(events, last_input());
    }
}

/// When a self-test key is due, and what its check says.
#[derive(Default)]
struct Selftest {
    /// A key is out: the seen-counter before it was sent.
    pending: Option<u32>,
    /// The hook's other events at the last self-test time ([`HookShared::events_seen`]).
    events: u32,
    /// [`last_input`] at the last self-test time, or once our own key was in.
    input: Option<u32>,
}

impl Selftest {
    /// At each self-test time, whether a key is due: none is out, and since the last time
    /// someone has used the PC (`input`, [`last_input`] now) without the hook seeing a key
    /// (`events`, its count now). Not when Windows could not tell, either time.
    fn due(&mut self, events: u32, input: Option<u32>) -> bool {
        let quiet = std::mem::replace(&mut self.events, events) == events;
        let before = std::mem::replace(&mut self.input, input);
        let used = before.zip(input).is_some_and(|(before, now)| before != now);
        self.pending.is_none() && quiet && used
    }

    /// The check 2 s after a key, from the hook's seen-counter and [`last_input`] now, which
    /// has our own key in it: that is nobody's use.
    fn check(&mut self, seen: u32, input: Option<u32>) -> Outcome {
        self.input = input;
        after_check(self.pending.take(), seen)
    }

    /// The hook was installed just now: a key still out and the keys seen so far (`events`)
    /// say nothing of this one, and there is nothing to test until the PC is used again.
    fn restart(&mut self, events: u32, input: Option<u32>) {
        *self = Selftest {
            pending: None,
            events,
            input,
        };
    }
}

thread_local! {
    static DOG: RefCell<Option<Dog>> = const { RefCell::new(None) };
}

impl Watchdog {
    /// Starts watching `hook` on a new thread. `on_reinstall` runs on that thread after
    /// every re-install attempt; [`KeyboardHook::is_alive`] tells how it went.
    ///
    /// If the watchdog's thread or window cannot be created, the watchdog does nothing;
    /// [`Watchdog::is_running`] then returns false.
    pub fn start(hook: Arc<Mutex<KeyboardHook>>, on_reinstall: impl Fn() + Send + 'static) -> Self {
        let shared = lock(&hook).shared();
        let dog = Dog {
            hook,
            shared,
            on_reinstall: Box::new(on_reinstall),
            // Read by `start_watching` once it has registered for session notices. Not
            // assumed unlocked: a snip started on the lock screen gets no WTS_SESSION_LOCK,
            // and its self-test key would wake the display every 30 s (2026-11-26).
            locked: true,
            session_notices: false,
            selftest: Selftest::default(),
        };
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("snip-watchdog".into())
            .spawn(move || {
                DOG.set(Some(dog));
                let class = wide(CLASS);
                // A hidden top-level window: power and display broadcasts do not reach
                // message-only windows.
                match create_window(&class, Some(watchdog_proc), false) {
                    Ok(hwnd) => {
                        start_watching(hwnd);
                        let _ = tx.send(Some(hwnd.0 as isize));
                        run_message_loop();
                    }
                    Err(_) => {
                        let _ = tx.send(None);
                    }
                }
                DOG.set(None);
            });
        let Ok(thread) = spawned else {
            return Watchdog {
                window: 0,
                thread: None,
            };
        };
        match rx.recv() {
            Ok(Some(window)) => Watchdog {
                window,
                thread: Some(thread),
            },
            _ => {
                let _ = thread.join();
                Watchdog {
                    window: 0,
                    thread: None,
                }
            }
        }
    }

    /// True while the watchdog's thread runs.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // SAFETY: posting to a window handle is safe even if the window is gone.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(self.window as *mut _)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
            let _ = thread.join();
        }
    }
}

/// Whether the 30 s self-test timer should run: off while the session is locked and Windows
/// is delivering session-change notices (so the watchdog wakes zero times while locked, and
/// restarts on `WTS_SESSION_UNLOCK`). When registration failed, the timer stays on as a
/// fallback.
fn selftest_timer_wanted(locked: bool, session_notices: bool) -> bool {
    !locked || !session_notices
}

fn sync_selftest_timer(hwnd: HWND, locked: bool, session_notices: bool) {
    if selftest_timer_wanted(locked, session_notices) {
        // SAFETY: `hwnd` is this thread's window; no callback, so WM_TIMER is posted.
        unsafe { SetTimer(Some(hwnd), TIMER_SELFTEST, SELFTEST_EVERY_MS, None) };
    } else {
        // SAFETY: `hwnd` is this thread's window; killing an unset timer fails harmlessly.
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_SELFTEST);
            let _ = KillTimer(Some(hwnd), TIMER_CHECK);
        }
    }
}

/// Whether session notices come (`register`) and whether the session is locked
/// (`locked_now`), read in that order: a lock or unlock after the read arrives as a notice,
/// while one between an earlier read and registering would be missed for good.
fn register_then_read(
    register: impl FnOnce() -> bool,
    locked_now: impl FnOnce() -> bool,
) -> (bool, bool) {
    let notices = register();
    (notices, locked_now())
}

fn start_watching(hwnd: HWND) {
    let (notices, locked) = register_then_read(
        // SAFETY: `hwnd` is this thread's window. Failure only means no session notices.
        || unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }.is_ok(),
        session_is_locked,
    );
    with_dog(|d| {
        d.session_notices = notices;
        d.locked = locked_flag_at_start(notices, locked);
        d.restart_selftest();
    });
    sync_selftest_timer(hwnd, locked, notices);
}

/// The watchdog's own locked flag at start: the state read now, but only while session
/// notices come to clear it at unlock. Without them it would stay set after an unlock and
/// skip every self-test; the self-test gate asks Windows for the lock state each time anyway.
fn locked_flag_at_start(notices: bool, locked: bool) -> bool {
    notices && locked
}

unsafe extern "system" fn watchdog_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == TIMER_SELFTEST => {
            start_selftest(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_CHECK => {
            check_selftest(hwnd);
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE => {
            match wp.0 as u32 {
                WTS_SESSION_LOCK => {
                    let notices = with_dog(|d| {
                        d.locked = true;
                        d.selftest.pending = None;
                        d.session_notices
                    });
                    sync_selftest_timer(hwnd, true, notices);
                }
                WTS_SESSION_UNLOCK => {
                    let notices = with_dog(|d| {
                        d.locked = false;
                        d.session_notices
                    });
                    sync_selftest_timer(hwnd, false, notices);
                    reinstall(hwnd);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            let event = wp.0 as u32;
            if event == PBT_APMRESUMEAUTOMATIC || event == PBT_APMRESUMESUSPEND {
                reinstall(hwnd);
            }
            LRESULT(1)
        }
        WM_DISPLAYCHANGE => {
            crate::invalidate_monitors_cache();
            reinstall(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: `hwnd` is this thread's window, being destroyed.
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SELFTEST);
                let _ = KillTimer(Some(hwnd), TIMER_CHECK);
                let _ = WTSUnRegisterSessionNotification(hwnd);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // SAFETY: the arguments are the ones Windows passed to this window procedure.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn with_dog<R: Default>(f: impl FnOnce(&mut Dog) -> R) -> R {
    DOG.with(|cell| match cell.try_borrow_mut() {
        Ok(mut slot) => slot.as_mut().map(f).unwrap_or_default(),
        Err(_) => R::default(),
    })
}

/// What Windows says now, for [`may_selftest`]: each asked only when needed, in this order.
struct Now {
    session_locked: fn() -> bool,
    desktop_interactive: fn() -> bool,
    foreground_elevated: fn() -> bool,
    full_screen_app: fn() -> bool,
    modifier_held: fn() -> bool,
}

const NOW: Now = Now {
    session_locked: session_is_locked,
    desktop_interactive: desktop_is_interactive,
    foreground_elevated: foreground_is_elevated,
    full_screen_app: foreground_is_full_screen,
    modifier_held,
};

/// Whether a due self-test key may go out: no lock notice came (`locked`), and, asked again
/// each time, the session is not locked, the input desktop is the user's, no elevated window or
/// full-screen app has the focus and no modifier is held. The lock screen still reports the
/// "Default" input desktop, so a missed lock notice would let the key through and keep the
/// display on.
fn may_selftest(locked: bool, now: &Now) -> bool {
    !locked
        && !(now.session_locked)()
        && (now.desktop_interactive)()
        && !(now.foreground_elevated)()
        && !(now.full_screen_app)()
        && !(now.modifier_held)()
}

/// Whether `SendInput` accepted both the key-down and key-up of the self-test key.
/// When UIPI or an anti-cheat driver blocks `SendInput` (returning 0, or fewer than 2),
/// the self-test is skipped rather than tearing down and reinstalling the hook in a loop.
fn selftest_sent(events_sent: u32) -> bool {
    events_sent == 2
}

/// What the check after a self-test does.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The hook saw the key, or none was out.
    Ok,
    /// The hook missed it: it is re-installed.
    Reinstall,
}

/// The check after a self-test, from the hook's seen-counter before the key was sent
/// (`seen_before`, `None` when none is out) and now (`seen_now`).
fn after_check(seen_before: Option<u32>, seen_now: u32) -> Outcome {
    match seen_before {
        Some(before) if before == seen_now => Outcome::Reinstall,
        _ => Outcome::Ok,
    }
}

/// When Windows last had input, injected keys included, in its tick count.
fn last_input() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a live local with its size filled in.
    unsafe { GetLastInputInfo(&mut info) }
        .as_bool()
        .then_some(info.dwTime)
}

fn start_selftest(hwnd: HWND) {
    // No dog (its state busy or gone): no self-test.
    let (due, locked) = with_dog(|d| {
        let events = d.shared.events_seen.load(Ordering::Relaxed);
        (d.selftest.due(events, last_input()), d.locked)
    });
    if !due || !may_selftest(locked, &NOW) {
        return;
    }
    let before = with_dog(|d| d.shared.selftests_seen.load(Ordering::Acquire));
    let sent = send_tagged_key(DUMMY_VK, SELFTEST_TAG);
    if !selftest_sent(sent) {
        tracing::debug!(sent, "keyboard hook self-test skipped: SendInput blocked");
        return;
    }
    with_dog(|d| d.selftest.pending = Some(before));
    // SAFETY: `hwnd` is this thread's window; no callback, so WM_TIMER is posted.
    unsafe { SetTimer(Some(hwnd), TIMER_CHECK, SELFTEST_WAIT_MS, None) };
}

fn check_selftest(hwnd: HWND) {
    // SAFETY: `hwnd` is this thread's window.
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_CHECK) };
    let missed = with_dog(|d| {
        let seen = d.shared.selftests_seen.load(Ordering::Acquire);
        let missed = d.selftest.check(seen, last_input()) == Outcome::Reinstall;
        if missed {
            d.shared.missed.store(true, Ordering::Release);
        }
        missed
    });
    if missed {
        reinstall(hwnd);
    }
}

/// Re-installs the hook now and reports it; any self-test in flight is dropped.
fn reinstall(hwnd: HWND) {
    // SAFETY: `hwnd` is this thread's window.
    let _ = unsafe { KillTimer(Some(hwnd), TIMER_CHECK) };
    // Take what is needed out of the state first: `on_reinstall` may take a while, and the
    // hook's lock must not be held while it runs.
    let hook = with_dog(|d| {
        d.restart_selftest();
        Some(Arc::clone(&d.hook))
    });
    let Some(hook) = hook else {
        return;
    };
    let _ = lock(&hook).reinstall();
    DOG.with(|cell| {
        if let Ok(slot) = cell.try_borrow()
            && let Some(d) = slot.as_ref()
        {
            (d.on_reinstall)();
        }
    });
}

/// True when a full-screen app (such as a game) is in front.
fn foreground_is_full_screen() -> bool {
    full_screen_game_monitor().is_full_screen_app()
}

/// True when any Win, Ctrl, Alt or Shift key is down.
fn modifier_held() -> bool {
    (0x10u16..=0xA5)
        .filter(|vk| is_modifier(*vk))
        // SAFETY: plain call.
        .any(|vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
}

/// True when the foreground window belongs to an elevated process, or to one whose token
/// cannot be read (which usually means the same).
pub(crate) fn foreground_is_elevated() -> bool {
    // SAFETY: plain call.
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return false;
    }
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out pointer.
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    // SAFETY: plain call; the handle is closed below.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return true;
    };
    let mut token = HANDLE::default();
    // SAFETY: `process` is valid; `token` is a valid out pointer.
    let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.is_ok();
    // SAFETY: `process` came from OpenProcess and is not used afterwards.
    let _ = unsafe { CloseHandle(process) };
    if !opened {
        return true;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0u32;
    // SAFETY: the buffer is a TOKEN_ELEVATION of the stated size; `token` is valid.
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    };
    // SAFETY: `token` came from OpenProcessToken and is not used afterwards.
    let _ = unsafe { CloseHandle(token) };
    read.is_err() || elevation.TokenIsElevated != 0
}

/// Whether this session is locked, as Windows reports it now. False when it cannot tell.
fn session_is_locked() -> bool {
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
        return false;
    }
    let locked = if (bytes as usize) >= size_of::<WTSINFOEXW>() {
        // SAFETY: Windows filled at least a WTSINFOEXW at `buffer` for WTSSessionInfoEx, and
        // the allocation is suitably aligned for it.
        let info = unsafe { &*(buffer.0 as *const WTSINFOEXW) };
        // SAFETY: level 1 is the only level, and its union member is WTSInfoExLevel1, read
        // only after the level is checked.
        info.Level == 1 && locked_from_flags(unsafe { info.Data.WTSInfoExLevel1.SessionFlags })
    } else {
        false
    };
    // SAFETY: `buffer` came from WTSQuerySessionInformationW and is freed once.
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    locked
}

/// `SessionFlags` of WTSINFOEX_LEVEL1_W: locked is WTS_SESSIONSTATE_LOCK; unlocked and
/// unknown are not.
fn locked_from_flags(flags: i32) -> bool {
    flags as u32 == WTS_SESSIONSTATE_LOCK
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::RemoteDesktop::WTS_SESSIONSTATE_UNLOCK;

    /// Started on the lock screen with no session notices, nothing would clear the flag at
    /// unlock: it is left clear, and the gate's live lock check keeps the key back meanwhile.
    #[test]
    fn a_lock_read_at_start_without_session_notices_leaves_the_flag_clear() {
        assert!(locked_flag_at_start(true, true));
        assert!(!locked_flag_at_start(true, false));
        assert!(!locked_flag_at_start(false, true));
        assert!(!locked_flag_at_start(false, false));
    }

    #[test]
    fn selftest_timer_pauses_while_locked_when_session_notices_are_active() {
        assert!(selftest_timer_wanted(false, true));
        assert!(!selftest_timer_wanted(true, true));
        // Without WTS session notifications, keep polling so unlock is still noticed.
        assert!(selftest_timer_wanted(true, false));
        assert!(selftest_timer_wanted(false, false));
    }

    /// An unlock while the watchdog registers for session notices sends it no notice, so the
    /// state is read after registering: read before, it stayed locked with its timer off.
    #[test]
    fn an_unlock_while_registering_is_not_missed() {
        let locked = std::cell::Cell::new(true);
        let (notices, was_locked) = register_then_read(
            || {
                locked.set(false);
                true
            },
            || locked.get(),
        );
        assert!(notices);
        assert!(!was_locked);
        assert!(selftest_timer_wanted(was_locked, notices));
    }

    /// A snip started on the lock screen must know it is locked, or its self-test key wakes
    /// the display every 30 s (2026-11-26). Windows reports the state in `SessionFlags`.
    #[test]
    fn session_flags_tell_locked_from_unlocked() {
        assert!(locked_from_flags(WTS_SESSIONSTATE_LOCK as i32));
        assert!(!locked_from_flags(WTS_SESSIONSTATE_UNLOCK as i32));
        // Unknown (WTS_SESSIONSTATE_UNKNOWN, -1): treated as unlocked, as before.
        assert!(!locked_from_flags(-1));
    }

    /// Runs `test` through self-test times 30 s apart, each `(events, input)` as the hook and
    /// Windows report them; a key sent counts as input 16 ms later until the next real one.
    /// Returns which times sent a key.
    fn sent(test: &mut Selftest, ticks: &[(u32, u32)]) -> Vec<bool> {
        let mut own = 0;
        (1u32..)
            .zip(ticks)
            .map(|(i, &(events, input))| {
                let due = test.due(events, Some(input.max(own)));
                if due {
                    own = i * 30_000 + 16;
                    test.pending = Some(0);
                    assert_eq!(test.check(1, Some(own)), Outcome::Ok);
                }
                due
            })
            .collect()
    }

    /// Our own key counts as input to Windows: sent every 30 s to an unused PC, it kept the
    /// display on for good (2026-12-22). One goes out after the mouse was last used, none
    /// while nobody is there, and one again once somebody is.
    #[test]
    fn an_unused_pc_gets_no_selftest() {
        let mut test = Selftest::default();
        test.restart(0, Some(5_000));
        let ticks = [
            (0, 5_000),
            (0, 55_000),
            (0, 55_000),
            (0, 55_000),
            (0, 55_000),
            (0, 171_000),
            (0, 171_000),
        ];
        assert_eq!(
            sent(&mut test, &ticks),
            [false, true, false, false, false, true, false]
        );
    }

    /// Keys the hook saw prove it alive: none is injected between them, nor after the user
    /// typed and left.
    #[test]
    fn typing_needs_no_selftest_and_leaves_none_behind() {
        let mut test = Selftest::default();
        test.restart(0, Some(0));
        let ticks = [(4, 29_000), (9, 58_000), (9, 58_000), (9, 58_000)];
        assert_eq!(sent(&mut test, &ticks), [false; 4]);
        // Then only the mouse is used: the hook is tested again.
        assert!(test.due(9, Some(149_000)));
        // Nor do keys seen before a re-install prove the new hook alive.
        test.restart(12, Some(150_000));
        assert!(test.due(12, Some(160_000)));
        // The count of keys wraps.
        test.events = u32::MAX;
        assert!(!test.due(0, Some(170_000)));
    }

    /// A use that could not be tested (a full-screen app was in front) sends no key later,
    /// when nobody is there and the display may be off. Nor does an unattended resume.
    #[test]
    fn an_untested_use_sends_no_key_once_nobody_is_there() {
        let mut test = Selftest::default();
        test.restart(0, Some(0));
        assert!(test.due(0, Some(20_000)), "due, but held back");
        assert!(!test.due(0, Some(20_000)));
        test.pending = Some(3);
        test.restart(0, Some(70_000));
        assert!(!test.due(0, Some(70_000)));
        assert_eq!(
            test.check(3, Some(70_000)),
            Outcome::Ok,
            "dropped by the re-install"
        );
    }

    /// Windows failing to tell when it last had input is nobody's use, going or coming back.
    #[test]
    fn a_failed_read_of_the_last_input_sends_no_key() {
        let mut test = Selftest::default();
        test.restart(0, Some(500));
        assert!(!test.due(0, None));
        assert!(!test.due(0, None));
        assert!(!test.due(0, Some(500)));
        assert!(test.due(0, Some(30_500)), "used again");
    }

    const CLEAR: Now = Now {
        session_locked: || false,
        desktop_interactive: || true,
        foreground_elevated: || false,
        full_screen_app: || false,
        modifier_held: || false,
    };

    /// Each check stops the key alone. The session's own lock state among them: a lock
    /// with no notice once let the key through and woke the display (7220a7f).
    #[test]
    fn a_selftest_goes_out_only_when_nothing_stops_it() {
        assert!(may_selftest(false, &CLEAR));
        assert!(!may_selftest(true, &CLEAR), "lock notice");
        let stopped = [
            Now {
                session_locked: || true,
                ..CLEAR
            },
            Now {
                desktop_interactive: || false,
                ..CLEAR
            },
            Now {
                foreground_elevated: || true,
                ..CLEAR
            },
            Now {
                full_screen_app: || true,
                ..CLEAR
            },
            Now {
                modifier_held: || true,
                ..CLEAR
            },
        ];
        for (i, now) in stopped.iter().enumerate() {
            assert!(!may_selftest(false, now), "check {i}");
        }
    }

    #[test]
    fn blocked_send_input_skips_the_selftest_without_reinstalling() {
        assert!(!selftest_sent(0));
        assert!(!selftest_sent(1));
        assert!(selftest_sent(2));
        // Because `pending` stays `None` when SendInput is blocked, `after_check` does not
        // ask for a reinstall.
        assert_eq!(after_check(None, 0), Outcome::Ok);
    }

    #[test]
    fn a_missed_selftest_reinstalls_the_hook_and_a_seen_one_does_not() {
        assert_eq!(after_check(Some(7), 7), Outcome::Reinstall);
        assert_eq!(after_check(Some(7), 8), Outcome::Ok);
        // The counter wrapped around while the key was out: still seen.
        assert_eq!(after_check(Some(u32::MAX), 0), Outcome::Ok);
        // None out (a re-install dropped it): nothing to do.
        assert_eq!(after_check(None, 7), Outcome::Ok);
    }
}
