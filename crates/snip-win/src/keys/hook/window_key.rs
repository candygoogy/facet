//! Alt+PrtScn when an administrator window has focus. A registered hotkey
//! consumes the press even if we ignore WM_HOTKEY. Hold it only over a usable
//! elevated window, so the hook can still pass e.g. desktop copies to Windows.
//! The registration, foreground notifications and key decisions share one thread.

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use snip_settings::{Key, Shortcut};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, MSG, WINEVENT_OUTOFCONTEXT, WM_HOTKEY,
};

use super::{
    HOOK, HookEvent, Trigger, refresh_window_key, usable_foreground_window, window_target,
};
use crate::keys::watchdog::window_elevation;

// Thread-local ID. The user's extra hotkeys have separate message queues.
const ID: i32 = 1;

pub(super) fn wanted(bindings: &[(Shortcut, Trigger)]) -> bool {
    let alt_print = Shortcut {
        key: Key::PrintScreen,
        alt: true,
        ctrl: false,
        shift: false,
        win: false,
    };
    // Match KeyMachine's priority, including extra keys from older settings.
    bindings
        .iter()
        .find(|(s, _)| *s == alt_print)
        .is_some_and(|(_, t)| *t == Trigger::WindowNow)
}

fn admin_target(
    delay: &AtomicBool,
    foreground: impl FnOnce() -> Option<isize>,
    elevated: impl FnOnce(isize) -> Option<bool>,
) -> Option<isize> {
    let hwnd = window_target(delay, foreground)?;
    (elevated(hwnd) == Some(true)).then_some(hwnd)
}

pub(super) struct Watch(HWINEVENTHOOK);

impl Watch {
    pub(super) fn start() -> Option<Self> {
        // SAFETY: the callback lives for the process. Out of context delivers
        // notifications to this thread's message loop without loading a DLL.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(foreground_changed),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.is_invalid() {
            tracing::warn!("Alt+PrtScn: cannot follow administrator windows");
            return None;
        }
        Some(Self(hook))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: this is the thread that installed the live hook above.
        let _ = unsafe { UnhookWinEvent(self.0) };
    }
}

unsafe extern "system" fn foreground_changed(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    // Defer all work, including querying the *current* foreground window,
    // until outside this potentially reentrant callback.
    // SAFETY: no preconditions.
    refresh_window_key(unsafe { GetCurrentThreadId() });
}

pub(super) struct Registered;

impl Drop for Registered {
    fn drop(&mut self) {
        // SAFETY: only constructed after successful registration on this thread.
        if unsafe { UnregisterHotKey(None, ID) }.is_err() {
            tracing::warn!("Alt+PrtScn: cannot release the hotkey");
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Hook,
    Hotkey,
}

pub(super) struct WindowKey<R = Registered> {
    held: Option<(isize, R)>,
    recent: [Option<(Route, isize, u32)>; 4],
}

impl<R> WindowKey<R> {
    pub(super) fn new() -> Self {
        Self {
            held: None,
            recent: [None; 4],
        }
    }

    fn sync(
        &mut self,
        target: Option<isize>,
        register: impl FnOnce(i32, HOT_KEY_MODIFIERS, u32) -> Option<R>,
        warning: &Once,
        warn: impl FnOnce(),
    ) {
        let Some(hwnd) = target else {
            self.held = None;
            return;
        };
        if let Some((current, _)) = &mut self.held {
            *current = hwnd;
        } else if let Some(guard) = register(ID, MOD_ALT | MOD_NOREPEAT, u32::from(VK_SNAPSHOT.0)) {
            self.held = Some((hwnd, guard));
        } else {
            warning.call_once(warn);
        }
    }

    // Compare the Windows event times, allowing 32 ms of skew between routes.
    // Several hook callbacks can run before the queue drains. Consume each
    // pair once. KeyMachine and MOD_NOREPEAT handle holds separately.
    fn first(&mut self, route: Route, hwnd: isize, time: u32) -> bool {
        for press in &mut self.recent {
            if let Some((other, target, tick)) = *press
                && route != other
                && target == hwnd
                && time.wrapping_sub(tick).cast_signed().unsigned_abs() <= 32
            {
                *press = None;
                return false;
            }
        }
        self.recent.rotate_left(1);
        self.recent[3] = Some((route, hwnd, time));
        true
    }

    pub(super) fn hooked(&mut self, hwnd: isize, time: u32) -> bool {
        self.first(Route::Hook, hwnd, time)
    }

    fn hotkey(&mut self, msg: &MSG, target: impl FnOnce() -> Option<isize>) -> Option<isize> {
        if msg.message != WM_HOTKEY
            || !msg.hwnd.is_invalid()
            || msg.wParam.0 != ID as usize
            || msg.lParam.0 != ((VK_SNAPSHOT.0 as isize) << 16 | MOD_ALT.0 as isize)
        {
            return None;
        }
        let hwnd = self.held.as_ref()?.0;
        (target() == Some(hwnd) && self.first(Route::Hotkey, hwnd, msg.time)).then_some(hwnd)
    }
}

pub(super) fn sync(delay: &AtomicBool) {
    static CONFLICT: Once = Once::new();
    let target = admin_target(delay, usable_foreground_window, |hwnd| {
        window_elevation(HWND(hwnd as *mut _))
    });
    HOOK.with_borrow_mut(|state| {
        let Some(state) = state else { return };
        state.window_key.sync(
            target,
            |id, modifiers, key| {
                // SAFETY: no window. The registration belongs to this thread's queue.
                unsafe { RegisterHotKey(None, id, modifiers, key) }
                    .ok()
                    .map(|()| Registered)
            },
            &CONFLICT,
            || {
                tracing::warn!(
                    "Alt+PrtScn unavailable over administrator windows, another program may hold it"
                );
            },
        );
    });
}

pub(super) fn dispatch(msg: &MSG) {
    let seen = Instant::now();
    HOOK.with_borrow_mut(|state| {
        let Some(state) = state else { return };
        if !state.shared.routing.load(Ordering::Acquire)
            && let Some(hwnd) = state.window_key.hotkey(msg, || {
                window_target(&state.capture_delay, usable_foreground_window)
            })
        {
            (state.on_event)(HookEvent::WindowCapture(hwnd, seen));
            tracing::info!("Alt+PrtScn: administrator hotkey delivered");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;

    fn message(time: u32) -> MSG {
        MSG {
            message: WM_HOTKEY,
            wParam: WPARAM(1),
            lParam: LPARAM((0x2c << 16) | 1),
            time,
            ..MSG::default()
        }
    }

    #[test]
    fn only_a_winning_window_binding_gets_a_second_route() {
        let alt = "Alt+PrtScn".parse().unwrap();
        let window = (alt, Trigger::WindowNow);
        assert!(!wanted(&[]));
        for action in [Trigger::Screenshot, Trigger::Record, Trigger::PinClipboard] {
            assert!(!wanted(&[(alt, action), window]));
            assert!(!wanted(&[(alt, action)]));
        }
        assert!(wanted(&[
            ("PrtScn".parse().unwrap(), Trigger::Screenshot),
            window
        ]));
    }

    #[test]
    fn only_a_usable_administrator_window_outside_countdown_wants_registration() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let delay = AtomicBool::new(true);
        assert_eq!(admin_target(&delay, || panic!(), |_| panic!()), None);
        delay.store(false, Ordering::Release);
        assert_eq!(admin_target(&delay, || None, |_| panic!()), None);
        for elevated in [None, Some(false), Some(true)] {
            let target = admin_target(
                &delay,
                || Some(42),
                |hwnd| {
                    assert_eq!(hwnd, 42);
                    elevated
                },
            );
            assert_eq!(target, (elevated == Some(true)).then_some(42));
        }
    }

    #[test]
    fn one_window_capture_per_press_in_either_order() {
        let counts = [
            "H", "W", "HW", "WH", "HH", "WW", "HWHW", "WHWH", "HHWW", "WWHH",
        ]
        .map(|order| {
            let mut key = WindowKey::new();
            key.sync(Some(42), |_, _, _| Some(()), &Once::new(), || panic!());
            let mut captures = Vec::new();
            for (i, route) in order.chars().enumerate() {
                let tick = (u32::MAX - 1).wrapping_add(i as u32 * 3);
                let capture = if route == 'H' {
                    key.hooked(42, tick).then_some(42)
                } else {
                    key.hotkey(&message(tick), || Some(42))
                };
                if let Some(hwnd) = capture {
                    captures.push(hwnd);
                }
            }
            assert!(captures.iter().all(|hwnd| *hwnd == 42));
            captures.len()
        });
        assert_eq!(counts, [1, 1, 1, 1, 2, 2, 2, 2, 2, 2]);
    }

    #[test]
    fn a_later_press_or_another_window_is_not_an_echo() {
        let mut key = WindowKey::new();
        key.sync(Some(42), |_, _, _| Some(()), &Once::new(), || panic!());
        assert!(key.hooked(42, 100));
        assert_eq!(key.hotkey(&message(250), || Some(42)), Some(42));
        assert!(key.hooked(43, 251));
        assert_eq!(key.hotkey(&message(270), || Some(43)), None);
        assert_eq!(key.hotkey(&message(280), || None), None);
    }

    #[test]
    fn no_other_print_screen_combination_fires_the_window_hotkey() {
        let mut key = WindowKey::new();
        key.sync(Some(42), |_, _, _| Some(()), &Once::new(), || panic!());
        for flags in 0..16 {
            let mut msg = message(5);
            msg.lParam = LPARAM((0x2c << 16) | flags);
            assert_eq!(key.hotkey(&msg, || Some(42)), (flags == 1).then_some(42));
        }
        let mut msg = message(6);
        msg.wParam = WPARAM(2);
        assert_eq!(key.hotkey(&msg, || panic!()), None);
        msg = message(7);
        msg.lParam = LPARAM((0x41 << 16) | 1);
        assert_eq!(key.hotkey(&msg, || panic!()), None);
    }

    #[test]
    fn a_conflict_warns_once_and_leaves_the_hook_alone_then_can_recover() {
        let warnings = Cell::new(0);
        let once = Once::new();
        for _ in 0..2 {
            let mut key = WindowKey::new();
            for _ in 0..2 {
                key.sync(
                    Some(42),
                    |_, _, _| None,
                    &once,
                    || warnings.set(warnings.get() + 1),
                );
                assert_eq!(key.hotkey(&message(0), || Some(42)), None);
            }
            assert!(key.hooked(42, 1));
            key.sync(Some(42), |_, _, _| Some(()), &once, || panic!());
            assert_eq!(key.hotkey(&message(200), || Some(42)), Some(42));
        }
        assert_eq!(warnings.get(), 1);
    }

    #[test]
    fn registration_ends_on_pass_through_and_on_thread_exit() {
        struct Lease<'a>(&'a Cell<u32>);
        impl Drop for Lease<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let drops = Cell::new(0);
        let register = |id, modifiers, key| {
            assert_eq!((id, modifiers, key), (1, MOD_ALT | MOD_NOREPEAT, 0x2c));
            Some(Lease(&drops))
        };
        let mut key = WindowKey::new();
        let once = Once::new();
        key.sync(None, |_, _, _| panic!(), &once, || panic!());
        key.sync(Some(42), register, &once, || panic!());
        key.sync(Some(43), |_, _, _| panic!(), &once, || panic!());
        assert_eq!(key.hotkey(&message(1), || Some(43)), Some(43));
        assert_eq!(drops.get(), 0);
        key.sync(None, register, &once, || panic!());
        assert_eq!(drops.get(), 1);
        assert_eq!(key.hotkey(&message(2), || Some(43)), None);
        key.sync(Some(43), register, &once, || panic!());
        drop(key);
        assert_eq!(drops.get(), 2);
    }
}
