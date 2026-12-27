//! Taking the whole keyboard for a moment, for the settings window's shortcut recorder.
//!
//! A window can't see every shortcut: Windows keeps the ones it owns (Win+Shift+S opens its
//! own Snipping Tool, PrtScn reaches a window only as a key-up), and Core's hook and
//! hotkeys take the keys snip already uses. So while the recorder listens, snip-ui installs
//! a low-level keyboard hook of its own. Installed after Core's, it runs first: it hands
//! each key to the recorder and swallows it, so neither Windows, Core nor the window acts
//! on it, and Core's shortcuts need no pause.
//!
//! Only keys typed on the keyboard are taken; injected ones (Core's watchdog self-test,
//! its dummy key, other programs' input) go on as usual. A key that was already down when
//! the capture started gets its key-up passed on, so Windows never sees a key stuck. After
//! [`KeyCapture::end`] new presses go on as usual too. Repeats and key-ups of keys taken
//! are still swallowed, since Windows never saw the original press. The hook is removed
//! once they are all up, or after [`END_WAIT`] at the latest.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, KillTimer, LLKHF_INJECTED, LLKHF_UP,
    MSG, PM_NOREMOVE, PeekMessageW, PostQuitMessage, PostThreadMessageW, SetTimer,
    SetWindowsHookExW, WH_KEYBOARD_LL, WM_APP, WM_QUIT, WM_TIMER, WM_USER,
};

use super::hook::{remember, unhook};
use crate::WinError;

/// After [`KeyCapture::end`], the longest the hook waits for the keys it took to come up.
pub const END_WAIT: Duration = Duration::from_secs(3);

/// Asks the hook thread to end the capture.
const WM_END: u32 = WM_APP + 2;

/// What the hook does with one key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    /// Hand it on to Windows.
    Pass,
    /// Swallow it; tell the recorder `(vk, down)` if `Some`.
    Swallow(Option<(u16, bool)>),
}

/// The capture's decisions, without Windows: which keys it took, and whether it is ending.
#[derive(Debug, Clone)]
pub(crate) struct CaptureState {
    /// Keys whose key-down was taken, so their key-up is taken too.
    held: [bool; 256],
    ending: bool,
}

impl CaptureState {
    pub(crate) fn new() -> CaptureState {
        CaptureState {
            held: [false; 256],
            ending: false,
        }
    }

    pub(crate) fn on_event(&mut self, vk: u32, down: bool, injected: bool) -> Action {
        let Ok(index) = usize::try_from(vk) else {
            return Action::Pass;
        };
        let Some(held) = self.held.get_mut(index) else {
            return Action::Pass;
        };
        let vk = u16::try_from(vk).unwrap_or(0);
        if injected {
            return Action::Pass;
        }
        if down {
            if self.ending {
                // A repeat must go to the same place as the key-up that ends it.
                return if *held {
                    Action::Swallow(None)
                } else {
                    Action::Pass
                };
            }
            *held = true;
            Action::Swallow(Some((vk, true)))
        } else if *held {
            *held = false;
            Action::Swallow((!self.ending).then_some((vk, false)))
        } else {
            Action::Pass
        }
    }

    /// From now on only repeats and releases of the keys taken are swallowed.
    pub(crate) fn end(&mut self) {
        self.ending = true;
    }

    /// Ending, with every key taken up again: the hook can go.
    pub(crate) fn finished(&self) -> bool {
        self.ending && !self.held.iter().any(|h| *h)
    }
}

/// The hook thread's state.
struct Thread {
    state: CaptureState,
    on_key: Box<dyn Fn(u16, bool) + Send>,
}

thread_local! {
    static CAPTURE: std::cell::RefCell<Option<Thread>> = const { std::cell::RefCell::new(None) };
}

/// The keyboard, taken while this lives (see the module's documentation). Dropping it
/// removes the hook at once; [`KeyCapture::end`] lets the keys still held come up first.
pub struct KeyCapture {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl KeyCapture {
    /// Installs the hook on a thread of its own. `on_key(vk, down)` runs on that thread,
    /// inside the hook's callback, for each key typed: it must return at once (a channel
    /// send), as every key on the system waits for it.
    pub fn start(on_key: impl Fn(u16, bool) + Send + 'static) -> Result<KeyCapture, WinError> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let on_key: Box<dyn Fn(u16, bool) + Send> = Box::new(on_key);
        let thread = std::thread::Builder::new()
            .name("snip-key-capture".into())
            .spawn(move || capture_thread(on_key, &ready_tx))
            .map_err(|_| WinError::failed("key capture: start the hook thread"))?;
        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(KeyCapture {
                thread_id,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(WinError::failed("key capture: the hook thread ended"))
            }
        }
    }

    /// Stops taking keys; the hook goes once the keys it took are up (at most [`END_WAIT`]),
    /// on its own thread. Returns at once.
    pub fn end(mut self) {
        // SAFETY: posting a message to a thread id is safe whatever the thread's state.
        let posted =
            unsafe { PostThreadMessageW(self.thread_id, WM_END, WPARAM(0), LPARAM(0)) }.is_ok();
        if posted {
            // The thread ends by itself; nothing waits for it.
            self.thread = None;
        }
    }
}

impl Drop for KeyCapture {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // SAFETY: posting a message to a thread id is safe whatever the thread's state.
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            let _ = thread.join();
        }
    }
}

/// Whether the hook should keep waiting for the keys it took to come up.
fn wait_for_key_ups(finished: bool, start_timer: impl FnOnce() -> usize) -> bool {
    // Without a deadline, one lost key-up would keep this detached hook alive.
    !finished && start_timer() != 0
}

fn capture_thread(
    on_key: Box<dyn Fn(u16, bool) + Send>,
    ready: &mpsc::Sender<Result<u32, WinError>>,
) {
    // Every key typed anywhere waits for this thread while the capture lasts: as Core's
    // hook thread, it runs above normal threads. A failure leaves it at normal priority.
    // SAFETY: the pseudo-handle of this thread.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    CAPTURE.set(Some(Thread {
        state: CaptureState::new(),
        on_key,
    }));
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid. Peeking creates this thread's message queue, so that
    // PostThreadMessageW works from the start.
    let _ = unsafe { PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE) };
    // SAFETY: no module name means this program's own module, which holds `capture_proc`.
    let module = match unsafe { GetModuleHandleW(None) } {
        Ok(m) => m,
        Err(e) => {
            let _ = ready.send(Err(WinError::from_win("GetModuleHandleW", &e)));
            return;
        }
    };
    // SAFETY: `capture_proc` has the signature a WH_KEYBOARD_LL hook needs and lives as
    // long as the program.
    let hook = match unsafe {
        SetWindowsHookExW(WH_KEYBOARD_LL, Some(capture_proc), Some(module.into()), 0)
    } {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(WinError::from_win("SetWindowsHookExW", &e)));
            return;
        }
    };
    // Listed for `remove_keyboard_hooks`, so a crash hands the keys back at once.
    remember(hook);
    // SAFETY: plain call.
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));

    // SAFETY: `msg` is valid for each call; the loop ends on WM_QUIT (0) or an error (-1).
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if !msg.hwnd.is_invalid() {
            continue;
        }
        match msg.message {
            WM_END => {
                let finished = CAPTURE.with_borrow_mut(|t| {
                    t.as_mut().is_none_or(|t| {
                        t.state.end();
                        t.state.finished()
                    })
                });
                if !wait_for_key_ups(finished, || {
                    let ms = u32::try_from(END_WAIT.as_millis()).unwrap_or(u32::MAX);
                    // SAFETY: a thread timer (no window); its WM_TIMER comes to this loop.
                    unsafe { SetTimer(None, 0, ms, None) }
                }) {
                    break;
                }
            }
            WM_TIMER => {
                // SAFETY: the timer set above, on this thread's queue.
                let _ = unsafe { KillTimer(None, msg.wParam.0) };
                break;
            }
            _ => {}
        }
    }
    unhook(hook);
    // Drops `on_key`.
    CAPTURE.set(None);
}

unsafe extern "system" fn capture_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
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

/// True to swallow the event.
fn decide(k: &KBDLLHOOKSTRUCT) -> bool {
    let injected = k.flags.0 & LLKHF_INJECTED.0 != 0;
    let down = k.flags.0 & LLKHF_UP.0 == 0;
    CAPTURE.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(t) = slot.as_mut() else {
            return false;
        };
        match t.state.on_event(k.vkCode, down, injected) {
            Action::Pass => false,
            Action::Swallow(report) => {
                if let Some((vk, down)) = report {
                    (t.on_key)(vk, down);
                }
                if t.state.finished() {
                    // SAFETY: plain call; ends this thread's message loop.
                    unsafe { PostQuitMessage(0) };
                }
                true
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LWIN: u32 = 0x5B;
    const SHIFT: u32 = 0xA0;
    const S: u32 = 0x53;

    #[test]
    fn keys_are_taken_and_reported() {
        let mut c = CaptureState::new();
        assert_eq!(
            c.on_event(LWIN, true, false),
            Action::Swallow(Some((0x5B, true)))
        );
        assert_eq!(
            c.on_event(S, true, false),
            Action::Swallow(Some((0x53, true)))
        );
        assert_eq!(
            c.on_event(S, false, false),
            Action::Swallow(Some((0x53, false)))
        );
    }

    #[test]
    fn injected_keys_and_ups_of_keys_held_before_go_on() {
        let mut c = CaptureState::new();
        assert_eq!(c.on_event(0xFF, true, true), Action::Pass);
        // Shift was down before the capture started: its key-up goes to Windows.
        assert_eq!(c.on_event(SHIFT, false, false), Action::Pass);
        assert_eq!(c.on_event(1000, true, false), Action::Pass);
    }

    #[test]
    fn a_failed_check_timer_cannot_leave_the_recorder_waiting_for_a_lost_key_up() {
        let mut c = CaptureState::new();
        c.on_event(S, true, false);
        c.end();
        assert!(wait_for_key_ups(c.finished(), || 9));
        assert!(
            !wait_for_key_ups(c.finished(), || 0),
            "no timer can wake the thread"
        );
        c.on_event(S, false, false);
        assert!(!wait_for_key_ups(c.finished(), || panic!(
            "all keys are up"
        )));
    }

    #[test]
    fn a_held_recorded_key_cannot_send_a_repeat_without_its_key_up() {
        let mut c = CaptureState::new();
        assert_eq!(
            c.on_event(S, true, false),
            Action::Swallow(Some((0x53, true)))
        );
        c.end();
        assert_eq!(c.on_event(S, true, true), Action::Pass);
        assert_eq!(c.on_event(S, true, false), Action::Swallow(None));
        assert_eq!(c.on_event(S, false, false), Action::Swallow(None));
        assert!(c.finished());
        // A fresh press after release belongs to the foreground program.
        assert_eq!(c.on_event(S, true, false), Action::Pass);
        assert_eq!(c.on_event(S, false, false), Action::Pass);
    }

    #[test]
    fn after_the_end_new_presses_pass_and_the_keys_taken_come_up_silently() {
        let mut c = CaptureState::new();
        c.on_event(LWIN, true, false);
        c.on_event(SHIFT, true, false);
        c.on_event(S, true, false);
        c.end();
        assert!(!c.finished());
        // A new key goes to Windows; the keys taken come up unseen, and silently.
        assert_eq!(c.on_event(0x41, true, false), Action::Pass);
        assert_eq!(c.on_event(S, false, false), Action::Swallow(None));
        assert_eq!(c.on_event(SHIFT, false, false), Action::Swallow(None));
        assert!(!c.finished());
        assert_eq!(c.on_event(LWIN, false, false), Action::Swallow(None));
        assert!(c.finished());
    }
}
