//! The low-level keyboard hook. It runs on its own thread; its callback only runs the
//! [`KeyMachine`] and hands the trigger, or the key for an overlay without the focus, to
//! its owner's `on_event`, on the hook thread itself: no second thread to wake on the way.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snip_settings::Shortcut;
use windows::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW,
    GetWindowDisplayAffinity, GetWindowRect, HC_ACTION, HHOOK, IsIconic, IsWindowVisible,
    KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_UP, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP, WM_HOTKEY,
    WM_QUIT, WM_USER,
};

use super::machine::{DUMMY_VK, Decision, KeyEvent, KeyMachine, OverlayKey, Trigger, is_modifier};
use crate::WinError;

mod window_key;

/// `dwExtraInfo` of the keys we inject ourselves ("SNID"): the dummy key, and the Esc that
/// closes a shell surface the overlay opened over ([`send_own_key`]). The hook hands them on.
const DUMMY_TAG: usize = 0x534E_4944;
/// `dwExtraInfo` of the watchdog's self-test key ("SNIP").
pub(crate) const SELFTEST_TAG: usize = 0x534E_4950;
/// Asks the hook thread to remove and install the hook again.
const WM_REINSTALL: u32 = WM_APP + 1;
const WM_REFRESH_WINDOW_KEY: u32 = WM_APP + 2;
/// How long [`KeyboardHook::reinstall`] waits for the hook thread.
const REPLY_TIMEOUT: Duration = Duration::from_secs(2);

/// State shared between the hook thread, its owner and the watchdog.
#[derive(Default)]
pub(crate) struct HookShared {
    /// The hook is installed, as far as this program knows.
    pub(crate) installed: AtomicBool,
    /// Self-test key events the callback has seen; the watchdog compares it over time.
    pub(crate) selftests_seen: AtomicU32,
    /// Every other key event the callback has seen: while they come, the hook is plainly
    /// alive and the watchdog sends no self-test key.
    pub(crate) events_seen: AtomicU32,
    /// The last self-test was not seen: Windows has probably removed the hook.
    pub(crate) missed: AtomicBool,
    /// The overlay's keys go to it ([`KeyRouting::set`]).
    pub(crate) routing: AtomicBool,
    /// Only Esc is taken ([`KeyRouting::set_escape_only`]).
    pub(crate) escape_only: AtomicBool,
    /// The overlay's keyboard selection runs ([`KeyRouting::set_keyboard_selection`]).
    pub(crate) keyboard_selection: AtomicBool,
    /// Pin to screen is enabled for the overlay.
    pins: AtomicBool,
}

/// Turns the forwarding of the overlay's keys on and off from any thread (see
/// [`KeyRouting::set`]).
#[derive(Clone)]
pub struct KeyRouting(Arc<HookShared>, u32);

impl KeyRouting {
    /// Start tracking shortcuts over administrator windows if bound. Call again
    /// whenever the shared capture delay starts or ends, even without a focus change.
    pub fn refresh_window_key(&self) {
        refresh_window_key(self.1);
    }

    /// Routing on or off, from the next key event. While on, the keys the overlay uses
    /// (Esc, Enter, Tab, Ctrl+C...) are swallowed and handed to `on_event` as
    /// [`HookEvent::Key`], so an overlay opened without the focus, over a full-screen
    /// program, gets them and the program does not.
    pub fn set(&self, on: bool) {
        self.0.routing.store(on, Ordering::Release);
        self.refresh_window_key();
    }

    /// Only Esc taken (a recording's countdown) on or off, from the next key event; every
    /// other key goes on to the program in front.
    pub fn set_escape_only(&self, on: bool) {
        self.0.escape_only.store(on, Ordering::Release);
        self.refresh_window_key();
    }

    /// The overlay's keyboard selection runs, from the next key event: while routing,
    /// Ctrl+arrows are the overlay's too.
    pub fn set_keyboard_selection(&self, on: bool) {
        self.0.keyboard_selection.store(on, Ordering::Release);
    }

    /// Route plain Ctrl+T while Pin to screen is enabled.
    pub fn set_pins(&self, on: bool) {
        self.0.pins.store(on, Ordering::Release);
    }
}

/// What the hook hands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    /// A binding fired; the hook's callback saw its key at the [`Instant`], so the receiver
    /// can tell how long the trigger took to reach it.
    Trigger(Trigger, Instant),
    /// A Win+Shift+S, R or T binding. Keep the actual key so only its own
    /// Windows link can count as an echo, even after a reassignment.
    ScreenClip(Shortcut, Trigger, Instant),
    /// Alt+PrtScn fired for a usable foreground window: its handle and when the hook saw it.
    WindowCapture(isize, Instant),
    /// A key for the overlay, while routing is on.
    Key(OverlayKey),
    /// The modifiers of a capture binding with Win started (`true`) or stopped (`false`)
    /// being held alone ([`KeyMachine::take_prefix_change`]): its key may be next. When the
    /// binding fires, only the event for its action comes.
    Prefix(bool),
    /// Alt+PrtScn went by, handed on to Windows, which copies the active window
    /// ([`Decision::PassWindowCopy`]); the callback saw it at the [`Instant`].
    WindowCopy(Instant),
}

/// What the hook callback needs, kept on the hook thread.
struct HookThread {
    bindings: Vec<(Shortcut, Trigger)>,
    machine: KeyMachine,
    window_keys: Vec<window_key::WindowKey>,
    /// Only the delay before opening the capture overlay.
    capture_delay: Arc<AtomicBool>,
    /// Runs inside the hook's callback ([`KeyboardHook::install`]).
    on_event: Box<dyn Fn(HookEvent) + Send>,
    shared: Arc<HookShared>,
}

thread_local! {
    static HOOK: RefCell<Option<HookThread>> = const { RefCell::new(None) };
}

/// The hooks installed now, as handle values, for [`remove_keyboard_hooks`]; 0 is a free
/// slot. Two can be installed for a moment while the bindings change.
static INSTALLED: [AtomicIsize; 4] = [const { AtomicIsize::new(0) }; 4];

/// Removes every keyboard hook this process has installed, at once and from any thread, so
/// the keys go straight back to Windows: for the crash handler. It takes no lock and
/// allocates nothing. Returns how many hooks it removed. The [`KeyboardHook`]s stay as they
/// are; this is meant for a process about to end.
pub fn remove_keyboard_hooks() -> usize {
    let mut removed = 0;
    for slot in &INSTALLED {
        let h = slot.swap(0, Ordering::AcqRel);
        if h != 0 {
            // SAFETY: `h` came from SetWindowsHookExW in this process, and taking it out of
            // its slot means nothing else here removes it (the hook thread's own removal of
            // the same handle would only fail). Windows lets any thread of the process
            // remove the hook.
            if unsafe { UnhookWindowsHookEx(HHOOK(h as *mut _)) }.is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// Lists `h` for [`remove_keyboard_hooks`].
pub(super) fn remember(h: HHOOK) {
    let value = h.0 as isize;
    for slot in &INSTALLED {
        if slot
            .compare_exchange(0, value, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return;
        }
    }
}

/// Removes the hook `h`, and its entry in the list.
pub(super) fn unhook(h: HHOOK) {
    let value = h.0 as isize;
    for slot in &INSTALLED {
        if slot
            .compare_exchange(value, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            break;
        }
    }
    // SAFETY: `h` came from SetWindowsHookExW. Fails harmlessly when Windows (or
    // `remove_keyboard_hooks`) already removed the hook.
    let _ = unsafe { UnhookWindowsHookEx(h) };
}

/// A low-level keyboard hook for the given bindings. Dropping it removes the hook.
pub struct KeyboardHook {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
    replies: Receiver<Result<(), WinError>>,
    shared: Arc<HookShared>,
}

impl KeyboardHook {
    /// Installs the hook on a new thread. `on_event` runs on the hook thread, inside the
    /// hook's callback, once per fired binding, once per key forwarded to the overlay (see
    /// [`KeyRouting::set`]), once per [`HookEvent::Prefix`] change and once
    /// per Alt+PrtScn handed to Windows ([`HookEvent::WindowCopy`]). Every
    /// key on the system waits for that callback, and Windows removes a hook that is slower
    /// than its LowLevelHooksTimeout, so `on_event` must return at once: hand the event on
    /// (a channel send and a `PostMessageW`, say) and never wait, lock or do the work.
    pub fn install(
        bindings: Vec<(Shortcut, Trigger)>,
        on_event: impl Fn(HookEvent) + Send + 'static,
    ) -> Result<Self, WinError> {
        Self::install_with_delay(bindings, Arc::default(), on_event)
    }

    /// Like [`Self::install`], sharing Core's countdown flag across hook replacements.
    pub fn install_with_delay(
        bindings: Vec<(Shortcut, Trigger)>,
        capture_delay: Arc<AtomicBool>,
        on_event: impl Fn(HookEvent) + Send + 'static,
    ) -> Result<Self, WinError> {
        let shared = Arc::new(HookShared::default());
        let state = HookThread {
            machine: KeyMachine::new(bindings.clone()),
            window_keys: window_key::bindings(&bindings),
            capture_delay,
            bindings,
            on_event: Box::new(on_event),
            shared: Arc::clone(&shared),
        };
        let (ready_tx, ready_rx) = mpsc::channel();
        let (reply_tx, reply_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("snip-hook".into())
            .spawn(move || hook_thread(state, &ready_tx, &reply_tx))
            .map_err(|_| WinError::failed("keyboard hook: start the hook thread"))?;
        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(KeyboardHook {
                thread_id,
                thread: Some(thread),
                replies: reply_rx,
                shared,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(WinError::failed("keyboard hook: the hook thread ended"))
            }
        }
    }

    /// True while the hook thread runs, the hook is installed and the watchdog's last
    /// self-test (if any) reached it. Windows removes a hook without notice, so only the
    /// self-test can tell.
    pub fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
            && self.shared.installed.load(Ordering::Acquire)
            && !self.shared.missed.load(Ordering::Acquire)
    }

    /// Removes the hook (if Windows has not already) and installs it again, with the key
    /// state reset. Waits up to 2 s for the hook thread.
    pub fn reinstall(&mut self) -> Result<(), WinError> {
        // Drop a reply that came after an earlier call gave up waiting.
        while self.replies.try_recv().is_ok() {}
        // SAFETY: posting a message to a thread id is safe whatever the thread's state.
        unsafe { PostThreadMessageW(self.thread_id, WM_REINSTALL, WPARAM(0), LPARAM(0)) }
            .map_err(|e| WinError::from_win("keyboard hook: ask for a re-install", &e))?;
        match self.replies.recv_timeout(REPLY_TIMEOUT) {
            Ok(result) => result,
            Err(_) => Err(WinError::failed(
                "keyboard hook: the hook thread did not answer",
            )),
        }
    }

    /// A handle to turn the forwarding of the overlay's keys on and off
    /// ([`KeyRouting::set`]) that needs no lock on the hook (the watchdog may hold it for a
    /// while).
    pub fn key_routing(&self) -> KeyRouting {
        KeyRouting(Arc::clone(&self.shared), self.thread_id)
    }

    pub(crate) fn shared(&self) -> Arc<HookShared> {
        Arc::clone(&self.shared)
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        // SAFETY: posting a message to a thread id is safe whatever the thread's state.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn install() -> Result<HHOOK, WinError> {
    // SAFETY: no module name means this program's own module, which holds `ll_proc`.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::from_win("GetModuleHandleW", &e))?;
    // SAFETY: `ll_proc` has the signature a WH_KEYBOARD_LL hook needs and lives as long as
    // the program.
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_proc), Some(module.into()), 0) }
        .map_err(|e| WinError::from_win("SetWindowsHookExW", &e))?;
    remember(hook);
    Ok(hook)
}

fn refresh_window_key(thread_id: u32) {
    // SAFETY: a pointer-free wakeup for the keyboard hook's message loop.
    let _ = unsafe { PostThreadMessageW(thread_id, WM_REFRESH_WINDOW_KEY, WPARAM(0), LPARAM(0)) };
}

fn hook_thread(
    state: HookThread,
    ready: &Sender<Result<u32, WinError>>,
    replies: &Sender<Result<(), WinError>>,
) {
    let shared = Arc::clone(&state.shared);
    let delay = Arc::clone(&state.capture_delay);
    let window_binding = !state.window_keys.is_empty();
    let mut watch = None;
    // Every key typed anywhere waits for this thread's callback, so it must run the moment
    // a key comes, even while a build keeps every core busy: TIME_CRITICAL (as keyboard
    // tools usually set their hook threads) puts it above every normal thread's dynamic
    // boosts. That costs nothing while it waits: it sleeps in GetMessageW, and each key
    // takes it a few microseconds (the machine, a channel send, a PostMessageW). If the
    // call fails, the thread stays at normal priority: slower under load, still correct.
    // SAFETY: the pseudo-handle of this thread.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    HOOK.set(Some(state));
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid. Peeking creates this thread's message queue, so that
    // PostThreadMessageW works from the start.
    let _ = unsafe { PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE) };
    let mut hook = match install() {
        Ok(h) => Some(h),
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    shared.installed.store(true, Ordering::Release);
    // SAFETY: plain call.
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));

    // SAFETY: `msg` is valid for each call; the loop ends on WM_QUIT (0) or an error (-1).
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if msg.hwnd.is_invalid() && msg.message == WM_REFRESH_WINDOW_KEY {
            if window_binding && watch.is_none() {
                watch = window_key::Watch::start();
            }
            if watch.is_some() {
                window_key::sync(&shared, &delay);
            }
            continue;
        }
        if msg.message == WM_HOTKEY {
            window_key::dispatch(&msg);
            continue;
        }
        if msg.hwnd.is_invalid() && msg.message == WM_REINSTALL {
            if let Some(h) = hook.take() {
                unhook(h);
            }
            HOOK.with_borrow_mut(|s| {
                if let Some(s) = s {
                    s.machine = KeyMachine::new(s.bindings.clone());
                }
            });
            let result = install().map(|h| hook = Some(h));
            shared.installed.store(result.is_ok(), Ordering::Release);
            if result.is_ok() {
                shared.missed.store(false, Ordering::Release);
            }
            if watch.is_some() {
                window_key::sync(&shared, &delay);
            }
            let _ = replies.send(result);
            continue;
        }
        // SAFETY: `msg` was filled in by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    drop(watch);
    if let Some(h) = hook {
        unhook(h);
    }
    shared.installed.store(false, Ordering::Release);
    // Drops `on_event` with the rest of the state.
    HOOK.set(None);
}

unsafe extern "system" fn ll_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lp.0 != 0 {
        // SAFETY: for HC_ACTION, lParam points to a KBDLLHOOKSTRUCT valid during the call.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if decide(k) {
            return LRESULT(1);
        }
    }
    // SAFETY: hands the hook's own arguments on unchanged.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Runs the machine for one event; true to swallow it.
fn decide(k: &KBDLLHOOKSTRUCT) -> bool {
    // Taken first, so the trigger's time includes the machine; reading the clock takes
    // tens of nanoseconds.
    let seen = Instant::now();
    let injected = k.flags.0 & LLKHF_INJECTED.0 != 0;
    let down = k.flags.0 & LLKHF_UP.0 == 0;
    HOOK.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(state) = slot.as_mut() else {
            return false;
        };
        if injected && k.dwExtraInfo == SELFTEST_TAG {
            state.shared.selftests_seen.fetch_add(1, Ordering::AcqRel);
            return true;
        }
        state.shared.events_seen.fetch_add(1, Ordering::Relaxed);
        let ev = KeyEvent {
            vk: u16::try_from(k.vkCode).unwrap_or(0),
            down,
            injected_by_us: injected && k.dwExtraInfo == DUMMY_TAG,
        };
        if ev.down && !ev.injected_by_us && !is_modifier(ev.vk) {
            state.machine.sync_modifiers(k.time, key_is_down);
        }
        state
            .machine
            .set_routing(state.shared.routing.load(Ordering::Acquire));
        state
            .machine
            .set_escape_only(state.shared.escape_only.load(Ordering::Acquire));
        state
            .machine
            .set_keyboard_selection(state.shared.keyboard_selection.load(Ordering::Acquire));
        state
            .machine
            .set_pins(state.shared.pins.load(Ordering::Acquire));
        let mut window_hwnd: isize = 0;
        let decision = state.machine.on_event_with(ev, || {
            match window_target(&state.capture_delay, usable_foreground_window) {
                Some(hwnd) => {
                    window_hwnd = hwnd;
                    true
                }
                None => false,
            }
        });
        // A few bit tests; `on_event` only hands the event on, the receiver does the work.
        if let Some(held) = state.machine.take_prefix_change() {
            (state.on_event)(HookEvent::Prefix(held));
        }
        match decision {
            Decision::Pass => false,
            Decision::PassWindowCopy => {
                (state.on_event)(HookEvent::WindowCopy(seen));
                false
            }
            Decision::Swallow => true,
            Decision::SwallowAndTrigger(t) => {
                let foreground = || {
                    if window_hwnd != 0 {
                        return window_hwnd;
                    }
                    // SAFETY: plain query, only while this shortcut is also registered.
                    unsafe { GetForegroundWindow() }.0 as isize
                };
                if window_key::hooked(
                    &mut state.window_keys,
                    &state.machine,
                    ev.vk,
                    foreground,
                    k.time,
                ) {
                    let event = match window_key::link_key(&state.machine, ev.vk) {
                        Some(key) => HookEvent::ScreenClip(key, t, seen),
                        None => window_key::event(t, window_hwnd, seen),
                    };
                    (state.on_event)(event);
                }
                true
            }
            Decision::SwallowAndForward(key) => {
                (state.on_event)(HookEvent::Key(key));
                true
            }
            Decision::PassAfterDummy => {
                send_tagged_key(DUMMY_VK, DUMMY_TAG);
                false
            }
        }
    })
}

fn window_target(
    capture_delay: &AtomicBool,
    foreground: impl FnOnce() -> Option<isize>,
) -> Option<isize> {
    if capture_delay.load(Ordering::Acquire) {
        None
    } else {
        foreground()
    }
}

#[test]
fn swallowed_shortcuts_repeat_silently_until_release_or_a_gap_in_the_hook() {
    use Decision::{Swallow, SwallowAndTrigger};

    for (shortcut, vk, held, trigger) in [
        ("PrtScn", 0x2c, &[][..], Trigger::FullScreenNow),
        ("Win+Shift+S", 0x53, &[0x5b, 0xa0][..], Trigger::Screenshot),
        ("Ctrl+F9", 0x78, &[0xa2][..], Trigger::Record),
    ] {
        let mut keys = KeyMachine::new(vec![(shortcut.parse().unwrap(), trigger)]);
        let mut event = |time, down| {
            if down {
                keys.sync_modifiers(time, |key| held.contains(&key));
            }
            keys.on_event(KeyEvent {
                vk,
                down,
                injected_by_us: false,
            })
        };
        // Windows sees only the modifiers. Even the slowest first repeat
        // can cross the wrap of the hook's millisecond timestamp.
        let fire = SwallowAndTrigger(trigger);
        assert_eq!(event(u32::MAX - 499, true), fire);
        for time in (500..=10_500).step_by(400) {
            assert_eq!(event(time, true), Swallow, "{shortcut} at {time}");
        }
        assert_eq!(event(10_501, false), Swallow);
        assert_eq!(event(10_502, true), fire);
        // Its release happened where the hook could not see it.
        assert_eq!(event(15_000, true), fire);
    }
}

#[test]
fn only_the_window_shortcut_passes_to_windows_during_a_screenshot_delay() {
    use Decision::{Pass, PassWindowCopy, SwallowAndTrigger};

    let delay = AtomicBool::new(true);
    let mut keys = KeyMachine::new(vec![
        ("Alt+PrtScn".parse().unwrap(), Trigger::WindowNow),
        ("PrtScn".parse().unwrap(), Trigger::FullScreenNow),
    ]);
    let mut event = |vk, down| {
        let key = KeyEvent {
            vk,
            down,
            injected_by_us: false,
        };
        keys.on_event_with(key, || window_target(&delay, || Some(42)).is_some())
    };
    let (alt, print) = (0xA4, 0x2C);
    assert_eq!(event(alt, true), Pass);
    assert_eq!(event(print, true), PassWindowCopy);
    assert!(window_target(&delay, || panic!("foreground queried during the delay")).is_none());
    delay.store(false, Ordering::Release);
    // A repeat and release still belong to Windows after the delay ends.
    assert_eq!(event(print, true), Pass);
    assert_eq!(event(print, false), Pass);
    assert_eq!(event(alt, false), Pass);
    delay.store(true, Ordering::Release);
    assert_eq!(
        event(print, true),
        SwallowAndTrigger(Trigger::FullScreenNow)
    );
    assert_eq!(event(print, false), Decision::Swallow);
    delay.store(false, Ordering::Release);
    assert_eq!(event(alt, true), Pass);
    assert_eq!(event(print, true), SwallowAndTrigger(Trigger::WindowNow));
}

fn can_capture_frame(raw: RECT, affinity: u32) -> bool {
    affinity == 0 && raw.right > raw.left && raw.bottom > raw.top
}

#[test]
fn alt_prt_scn_leaves_an_excluded_foreground_window_to_windows() {
    let area = RECT {
        left: -20,
        top: 0,
        right: 100,
        bottom: 40,
    };
    assert!(can_capture_frame(area, 0));
    assert!(!can_capture_frame(RECT::default(), 0));
    assert!(
        !can_capture_frame(area, 0x11),
        "the pixels behind it would be saved"
    );
    assert!(
        !can_capture_frame(area, 1),
        "only a black picture would be saved"
    );
}

/// The foreground window when Alt+PrtScn goes down, if Facet can capture it: visible, not
/// minimised, not the shell's desktop (`Progman` or `WorkerW`), non-empty and intersecting
/// a monitor. Leave display-affinity windows to Windows and its existing warning.
/// No enumeration, window titles or DWM frame queries in the keyboard hook.
fn usable_foreground_window() -> Option<isize> {
    // SAFETY: plain read-only query.
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        return None;
    }
    // SAFETY: plain read-only queries on a window handle.
    if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
        return None;
    }
    let mut buf = [0u16; 16];
    // SAFETY: the stack buffer is valid for its slice length.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    let class = &buf[..usize::try_from(n).unwrap_or(0).min(buf.len())];
    if ["Progman", "WorkerW"]
        .iter()
        .any(|name| class.iter().copied().eq(name.encode_utf16()))
    {
        return None;
    }
    let mut raw = RECT::default();
    // SAFETY: `raw` is a live local; a vanished window makes the call fail.
    unsafe { GetWindowRect(hwnd, &mut raw) }.ok()?;
    let mut affinity = 0;
    // SAFETY: a valid out parameter. As in foreground_hides, unknown affinity
    // leaves Windows' own capture protection in effect.
    let _ = unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) };
    if !can_capture_frame(raw, affinity) {
        return None;
    }
    // The virtual screen includes gaps between monitors. Leave those to Windows too.
    // SAFETY: the call only reads the local RECT.
    if unsafe { MonitorFromRect(&raw, MONITOR_DEFAULTTONULL) }.is_invalid() {
        return None;
    }
    Some(hwnd.0 as isize)
}

/// Windows' current state of a key.
fn key_is_down(vk: u16) -> bool {
    // SAFETY: plain call.
    let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
    state < 0
}

/// Injects a key-down and key-up of `vk` tagged as our own ([`DUMMY_TAG`]), which the hook
/// hands on untouched; returns how many events Windows took (2 on success).
pub(crate) fn send_own_key(vk: u16) -> u32 {
    send_tagged_key(vk, DUMMY_TAG)
}

/// Injects a key-down and key-up of `vk` tagged with `tag`; returns how many events Windows
/// took (2 on success).
pub(crate) fn send_tagged_key(vk: u16, tag: usize) -> u32 {
    let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: tag,
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    // SAFETY: the array holds two filled-in keyboard INPUTs of the stated size.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) }
}
