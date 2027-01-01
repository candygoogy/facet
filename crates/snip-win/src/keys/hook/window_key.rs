//! Hooked shortcuts when an administrator window has focus. A registered hotkey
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
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, MSG, WINEVENT_OUTOFCONTEXT, WM_HOTKEY,
};

use super::{
    HOOK, HookEvent, HookShared, KeyMachine, Trigger, refresh_window_key, usable_foreground_window,
    window_target,
};
use crate::keys::hotkey::modifiers;
use crate::keys::watchdog::window_elevation;

// Only these three Windows keys can also reach the app as a link.
pub(super) fn link_key(machine: &KeyMachine, vk: u16) -> Option<Shortcut> {
    let letter = char::from_u32(u32::from(vk))?;
    let key = Shortcut {
        key: Key::Letter(letter),
        win: true,
        shift: true,
        ctrl: false,
        alt: false,
    };
    (windows_key(key) && machine.matches(&key, vk)).then_some(key)
}

// Windows can accept a plain PrtScn registration but copy the screen
// without ever delivering WM_HOTKEY. Filtering that message cannot give
// a modified press back to Windows.
fn windows_key(s: Shortcut) -> bool {
    match s.key {
        Key::Letter('S' | 'R' | 'T') => s.win && s.shift && !s.ctrl && !s.alt,
        Key::PrintScreen => !s.shift && !s.ctrl && !s.alt, // Plain or Win+PrtScn.
        Key::F(12) => true,                                // Reserved for the debugger.
        _ => false,
    }
}

pub(super) fn bindings<R>(hooked: &[(Shortcut, Trigger)]) -> Vec<WindowKey<R>> {
    let mut keys = Vec::new();
    for (i, &(shortcut, trigger)) in hooked.iter().enumerate() {
        // KeyMachine takes the first match, including older bindings on Alt+PrtScn.
        if windows_key(shortcut) || hooked[..i].iter().any(|&(s, _)| s == shortcut) {
            continue;
        }
        let Some(vk) = shortcut.key.vk() else {
            continue;
        };
        // At most 61 virtual keys, with 16 combinations of modifiers each.
        let Ok(id) = i32::try_from(keys.len() + 1) else {
            break;
        };
        keys.push(WindowKey {
            shortcut,
            trigger,
            id,
            // Each shortcut gets its own sequence of registration IDs.
            stride: hooked.len().min(61 * 16) as i32,
            vk,
            held: None,
            recent: [None; 4],
            conflict: Once::new(),
        });
    }
    keys
}

fn available(shared: &HookShared) -> bool {
    !shared.routing.load(Ordering::Acquire) && !shared.escape_only.load(Ordering::Acquire)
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
            tracing::warn!("keyboard shortcuts: cannot follow administrator windows");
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

pub(super) struct Registered(i32);

impl Drop for Registered {
    fn drop(&mut self) {
        // SAFETY: only constructed after successful registration on this thread.
        if unsafe { UnregisterHotKey(None, self.0) }.is_err() {
            tracing::warn!(id = self.0, "cannot release administrator hotkey");
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Hook,
    Hotkey,
}

pub(super) struct WindowKey<R = Registered> {
    shortcut: Shortcut,
    trigger: Trigger,
    id: i32,
    stride: i32,
    vk: u16,
    conflict: Once,
    held: Option<(isize, R)>,
    recent: [Option<(Route, isize, u32)>; 4],
}

impl<R> WindowKey<R> {
    fn sync(
        &mut self,
        target: Option<isize>,
        register: impl FnOnce(i32, HOT_KEY_MODIFIERS, u32) -> Option<R>,
        window_conflict: &Once,
        warn: impl FnOnce(),
    ) {
        if self.held.as_ref().map(|(hwnd, _)| *hwnd) == target {
            return;
        }
        if self.held.take().is_some() {
            // WM_HOTKEY carries no window, and a switch and press may share
            // a tick. Retire this ID before registering for a new target.
            // Application IDs end at 0xbfff. Wrap to this shortcut's first ID.
            self.id += self.stride;
            if self.id > 0xbfff {
                self.id = (self.id - 1) % self.stride + 1;
            }
        }
        let Some(hwnd) = target else { return };
        if let Some(guard) = register(self.id, modifiers(&self.shortcut), u32::from(self.vk)) {
            self.held = Some((hwnd, guard));
        } else if self.trigger == Trigger::WindowNow {
            window_conflict.call_once(warn);
        } else {
            self.conflict.call_once(warn);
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

    fn hotkey(&mut self, msg: &MSG, target: impl FnOnce() -> Option<isize>) -> Option<isize> {
        if msg.message != WM_HOTKEY
            || !msg.hwnd.is_invalid()
            || msg.wParam.0 != self.id as usize
            || msg.lParam.0
                != ((self.vk as isize) << 16
                    | (modifiers(&self.shortcut).0 & !MOD_NOREPEAT.0) as isize)
        {
            return None;
        }
        let hwnd = self.held.as_ref()?.0;
        (target() == Some(hwnd) && self.first(Route::Hotkey, hwnd, msg.time)).then_some(hwnd)
    }
}

// A hook that sees the press remains the fast path. For a registered
// combination, pair it only with that chord on the same foreground window.
pub(super) fn hooked<R>(
    keys: &mut [WindowKey<R>],
    machine: &KeyMachine,
    vk: u16,
    foreground: impl FnOnce() -> isize,
    time: u32,
) -> bool {
    let Some(key) = keys
        .iter_mut()
        .find(|k| k.held.is_some() && machine.matches(&k.shortcut, vk))
    else {
        return true;
    };
    key.first(Route::Hook, foreground(), time)
}

pub(super) fn event(trigger: Trigger, hwnd: isize, seen: Instant) -> HookEvent {
    if trigger == Trigger::WindowNow {
        HookEvent::WindowCapture(hwnd, seen)
    } else {
        HookEvent::Trigger(trigger, seen)
    }
}

pub(super) fn sync(shared: &HookShared, delay: &AtomicBool) {
    static WINDOW_CONFLICT: Once = Once::new();
    let target = if available(shared) {
        admin_target(delay, usable_foreground_window, |hwnd| {
            window_elevation(HWND(hwnd as *mut _))
        })
    } else {
        None
    };
    HOOK.with_borrow_mut(|state| {
        let Some(state) = state else { return };
        for key in &mut state.window_keys {
            let shortcut = key.shortcut;
            let failure = std::cell::Cell::new(None);
            key.sync(
                target,
                |id, modifiers, key| {
                    // SAFETY: no window. The registration belongs to this thread's queue.
                    match unsafe { RegisterHotKey(None, id, modifiers, key) } {
                        Ok(()) => Some(Registered(id)),
                        Err(error) => {
                            failure.set(Some(error));
                            None
                        }
                    }
                },
                &WINDOW_CONFLICT,
                || {
                    if let Some(error) = failure.take() {
                        tracing::warn!(%error, "{shortcut} unavailable over administrator windows");
                    }
                },
            );
        }
    });
}

pub(super) fn dispatch(msg: &MSG) {
    let seen = Instant::now();
    HOOK.with_borrow_mut(|state| {
        let Some(state) = state else { return };
        if available(&state.shared)
            && let Some(key) = state
                .window_keys
                .iter_mut()
                .find(|k| k.id as usize == msg.wParam.0)
            && let Some(hwnd) = key.hotkey(msg, || {
                window_target(&state.capture_delay, usable_foreground_window)
            })
        {
            (state.on_event)(event(key.trigger, hwnd, seen));
            tracing::info!("{}: administrator hotkey delivered", key.shortcut);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::MOD_ALT;
    use windows::Win32::UI::WindowsAndMessaging::WM_HOTKEY;

    fn window_key<R>() -> WindowKey<R> {
        bindings(&[("Alt+PrtScn".parse().unwrap(), Trigger::WindowNow)])
            .pop()
            .unwrap()
    }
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
    fn every_binding_on_normal_and_administrator_windows_checks_all_modifiers() {
        use crate::keys::{Decision, KeyEvent};
        use Trigger::*;
        // Key, action, VK, exact modifiers and whether Windows keeps the key.
        for (text, trigger, vk, flags, windows) in [
            ("Win+Shift+S", Screenshot, 0x53, 12, true),
            ("Win+Shift+R", Record, 0x52, 12, true),
            ("Win+Shift+T", TextExtractor, 0x54, 12, true),
            ("Win+Shift+C", ColorPicker, 0x43, 12, false),
            ("Ctrl+Alt+V", PinClipboard, 0x56, 3, false),
            ("PrtScn", Screenshot, 0x2c, 0, true),
            ("PrtScn", FullScreenNow, 0x2c, 0, true),
            ("Win+PrtScn", Record, 0x2c, 8, true),
            ("Alt+PrtScn", WindowNow, 0x2c, 1, false),
            ("Alt+PrtScn", Record, 0x2c, 1, false),
            ("Ctrl+PrtScn", Screenshot, 0x2c, 2, false),
            ("F8", Screenshot, 0x77, 0, false),
            ("Ctrl+Shift+4", Record, 0x34, 6, false),
            ("Alt+T", TextExtractor, 0x54, 1, false),
            ("Win+Ctrl+Alt+Shift+S", Screenshot, 0x53, 15, false),
            ("Ctrl+F12", PinClipboard, 0x7b, 2, true),
        ] {
            let binding = [(text.parse().unwrap(), trigger)];
            for admin in [false, true] {
                for held in 0..16 {
                    let mut keys = bindings(&binding);
                    assert_eq!(keys.len(), usize::from(!windows), "{text}");
                    for key in &mut keys {
                        key.sync(
                            admin.then_some(42),
                            |id, m, code| {
                                assert!(admin);
                                assert_eq!((id, m.0, code), (1, 0x4000 | flags, vk), "{text}");
                                Some(())
                            },
                            &Once::new(),
                            || panic!(),
                        );
                    }
                    let mut msg = message(5);
                    msg.lParam = LPARAM(((vk << 16) | held) as isize);
                    let hotkey = keys
                        .iter_mut()
                        .find_map(|k| k.hotkey(&msg, || Some(42)).map(|_| k.trigger));
                    assert_eq!(
                        hotkey,
                        (admin && !windows && held == flags).then_some(trigger),
                        "{text}, modifiers {held}"
                    );
                    if !admin {
                        let mut machine = KeyMachine::new(binding.to_vec());
                        let down = |vk| KeyEvent {
                            vk,
                            down: true,
                            injected_by_us: false,
                        };
                        for (flag, code) in [(1, 0x12), (2, 0x11), (4, 0x10), (8, 0x5b)] {
                            if held & flag != 0 {
                                machine.on_event(down(code));
                            }
                        }
                        let normal = match machine.on_event(down(vk as u16)) {
                            Decision::SwallowAndTrigger(t) => Some(t),
                            Decision::Pass | Decision::PassWindowCopy => None,
                            d => panic!("unexpected {d:?}"),
                        };
                        assert_eq!(
                            normal,
                            (held == flags).then_some(trigger),
                            "{text}, modifiers {held}"
                        );
                        let linked = matches!(vk, 0x52..=0x54) && held == 12; // R, S, T
                        assert_eq!(link_key(&machine, vk as u16).is_some(), linked);
                    }
                }
            }
        }
    }

    #[test]
    fn different_chords_on_one_key_have_independent_registrations_and_echoes() {
        let alt = "Alt+PrtScn".parse().unwrap();
        let ctrl = "Ctrl+PrtScn".parse().unwrap();
        let actions = [
            (alt, Trigger::Record),
            (ctrl, Trigger::Screenshot),
            (alt, Trigger::WindowNow),
        ];
        let mut keys = bindings(&actions);
        assert_eq!(keys.len(), 2);
        let once = Once::new();
        for key in &mut keys {
            key.sync(Some(42), |id, _, _| (id == 1).then_some(()), &once, || {});
        }
        let mut ctrl_msg = message(2);
        ctrl_msg.wParam = WPARAM(2);
        ctrl_msg.lParam = LPARAM((0x2c << 16) | 2);
        assert_eq!(keys[1].hotkey(&ctrl_msg, || panic!()), None);
        let mut machine = KeyMachine::new(actions.to_vec());
        machine.sync_modifiers(0, |vk| vk == 0xa2);
        assert!(hooked(&mut keys, &machine, 0x2c, || panic!(), 2));
        keys[1].sync(Some(42), |_, _, _| Some(()), &once, || panic!());
        let seen = Instant::now();
        assert_eq!(keys[0].hotkey(&message(1), || Some(42)), Some(42));
        assert_eq!(
            event(keys[0].trigger, 42, seen),
            HookEvent::Trigger(Trigger::Record, seen)
        );
        assert!(hooked(&mut keys, &machine, 0x2c, || 42, 2));
        assert_eq!(keys[1].hotkey(&ctrl_msg, || Some(42)), None);
        machine.sync_modifiers(0, |vk| vk == 0xa4);
        assert!(!hooked(&mut keys, &machine, 0x2c, || 42, 3));
        assert_eq!(
            event(window_key::<()>().trigger, 42, seen),
            HookEvent::WindowCapture(42, seen)
        );
    }

    #[test]
    fn overlay_and_escape_only_routing_release_the_hotkeys() {
        let shared = HookShared::default();
        for routing in [true, false] {
            for escape in [true, false] {
                shared.routing.store(routing, Ordering::Release);
                shared.escape_only.store(escape, Ordering::Release);
                assert_eq!(available(&shared), !routing && !escape);
            }
        }
    }

    #[test]
    fn only_a_winning_window_binding_gets_the_active_window_action() {
        let alt = "Alt+PrtScn".parse().unwrap();
        let window = (alt, Trigger::WindowNow);
        let wanted = |keys: &[(Shortcut, Trigger)]| {
            bindings::<()>(keys)
                .iter()
                .any(|k| k.trigger == Trigger::WindowNow)
        };
        assert!(bindings::<()>(&[]).is_empty());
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
            let mut key = window_key();
            key.sync(Some(42), |_, _, _| Some(()), &Once::new(), || panic!());
            let mut captures = Vec::new();
            for (i, route) in order.chars().enumerate() {
                let tick = (u32::MAX - 1).wrapping_add(i as u32 * 3);
                let capture = if route == 'H' {
                    key.first(Route::Hook, 42, tick).then_some(42)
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
        let mut key = window_key();
        key.sync(Some(42), |_, _, _| Some(()), &Once::new(), || panic!());
        assert!(key.first(Route::Hook, 42, 100));
        assert_eq!(key.hotkey(&message(250), || Some(42)), Some(42));
        assert!(key.first(Route::Hook, 43, 251));
        assert_eq!(key.hotkey(&message(270), || Some(43)), None);
        assert_eq!(key.hotkey(&message(280), || None), None);
    }

    #[test]
    fn a_queued_press_for_one_window_never_acts_on_the_next() {
        let mut key = window_key();
        let register = |_, _, _| Some(());
        let once = Once::new();
        key.sync(Some(42), register, &once, || panic!());
        let mut queued = message(5);
        queued.wParam = WPARAM(key.id as usize);
        key.sync(Some(43), register, &once, || panic!());
        assert_eq!(key.hotkey(&queued, || Some(43)), None);
        let mut current = message(5);
        current.wParam = WPARAM(key.id as usize);
        assert_eq!(key.hotkey(&current, || Some(43)), Some(43));
        key.sync(None, register, &once, || panic!());
        key.sync(Some(42), register, &once, || panic!());
        assert_eq!(key.hotkey(&queued, || Some(42)), None);
        assert_eq!(key.hotkey(&current, || Some(42)), None);
    }

    #[test]
    fn ids_stay_separate_when_one_key_turns_over_more_often() {
        let mut keys = bindings(&[
            ("Alt+PrtScn".parse().unwrap(), Trigger::WindowNow),
            ("Ctrl+Alt+V".parse().unwrap(), Trigger::PinClipboard),
        ]);
        let once = Once::new();
        let register = |_, _, _| Some(());
        keys[1].sync(Some(42), register, &once, || panic!());
        // A conflict or a release on one combination must never reuse
        // another's ID, including at the end of the application ID range.
        for hwnd in 1..=0xc000 {
            keys[0].sync(Some(hwnd), register, &once, || panic!());
            assert_ne!(keys[0].id, keys[1].id);
            assert!((1..=0xbfff).contains(&keys[0].id));
        }
    }

    #[test]
    fn no_other_print_screen_combination_fires_the_window_hotkey() {
        let mut key = window_key();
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
            let mut key = window_key();
            for _ in 0..2 {
                key.sync(
                    Some(42),
                    |_, _, _| None,
                    &once,
                    || warnings.set(warnings.get() + 1),
                );
                assert_eq!(key.hotkey(&message(0), || Some(42)), None);
            }
            assert!(key.first(Route::Hook, 42, 1));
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
        let registrations = Cell::new(0);
        let register = |id, modifiers, key| {
            registrations.set(registrations.get() + 1);
            assert_eq!(
                (id, modifiers, key),
                (registrations.get(), MOD_ALT | MOD_NOREPEAT, 0x2c)
            );
            assert_eq!(drops.get() as i32, id - 1);
            Some(Lease(&drops))
        };
        let mut key = window_key();
        let once = Once::new();
        key.sync(None, |_, _, _| panic!(), &once, || panic!());
        key.sync(Some(42), register, &once, || panic!());
        key.sync(Some(42), |_, _, _| panic!(), &once, || panic!());
        assert_eq!(key.hotkey(&message(1), || Some(42)), Some(42));
        assert_eq!(drops.get(), 0);
        key.sync(Some(43), register, &once, || panic!());
        assert_eq!(drops.get(), 1);
        key.sync(None, register, &once, || panic!());
        assert_eq!(drops.get(), 2);
        assert_eq!(key.hotkey(&message(2), || Some(43)), None);
        key.sync(Some(43), register, &once, || panic!());
        drop(key);
        assert_eq!(drops.get(), 3);
    }
}
