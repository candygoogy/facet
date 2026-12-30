//! Normal registered hotkeys (`RegisterHotKey`), for the user's own keys. A plain PrtScn
//! hotkey fired with Alt or Win held too. The hook handles PrtScn. Its thread also
//! registers eligible shortcuts while an administrator window has focus.

use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;

use snip_settings::Shortcut;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT, WM_USER,
};

use super::machine::Trigger;

/// Registered hotkeys, served on their own thread. Dropping it unregisters them.
pub struct HotKeys {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl HotKeys {
    /// Registers every binding. `on_trigger` runs on the hotkeys' thread, once per press;
    /// holding a key down does not repeat it.
    ///
    /// All or nothing: if any combination cannot be registered (another program holds it,
    /// or its key has no key code), none stays registered and the error lists those that
    /// failed, so the caller can try again without them. If the thread cannot start, the
    /// error lists every binding.
    pub fn register(
        bindings: Vec<(Shortcut, Trigger)>,
        on_trigger: impl Fn(Trigger) + Send + 'static,
    ) -> Result<Self, Vec<Shortcut>> {
        let all: Vec<Shortcut> = bindings.iter().map(|(s, _)| *s).collect();
        let (tx, rx) = mpsc::channel();
        let Ok(thread) = std::thread::Builder::new()
            .name("snip-hotkeys".into())
            .spawn(move || hotkey_thread(&bindings, on_trigger, &tx))
        else {
            return Err(all);
        };
        match rx.recv() {
            Ok(Ok(thread_id)) => Ok(HotKeys {
                thread_id,
                thread: Some(thread),
            }),
            Ok(Err(taken)) => {
                let _ = thread.join();
                Err(taken)
            }
            Err(_) => {
                let _ = thread.join();
                Err(all)
            }
        }
    }
}

impl Drop for HotKeys {
    fn drop(&mut self) {
        // SAFETY: posting a message to a thread id is safe whatever the thread's state.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) fn modifiers(s: &Shortcut) -> HOT_KEY_MODIFIERS {
    let mut m = MOD_NOREPEAT;
    for (held, flag) in [
        (s.win, MOD_WIN),
        (s.ctrl, MOD_CONTROL),
        (s.alt, MOD_ALT),
        (s.shift, MOD_SHIFT),
    ] {
        if held {
            m |= flag;
        }
    }
    m
}

fn hotkey_thread(
    bindings: &[(Shortcut, Trigger)],
    on_trigger: impl Fn(Trigger),
    ready: &Sender<Result<u32, Vec<Shortcut>>>,
) {
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid. Peeking creates this thread's message queue, so that
    // PostThreadMessageW works from the start.
    let _ = unsafe { PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE) };
    // Hotkey ids are the binding's index plus one.
    let mut registered = Vec::new();
    let mut taken = Vec::new();
    for (i, (s, _)) in bindings.iter().enumerate() {
        let id = i32::try_from(i + 1).unwrap_or(i32::MAX);
        let ok = s.key.vk().is_some_and(|vk| {
            // SAFETY: no window means WM_HOTKEY goes to this thread's queue.
            unsafe { RegisterHotKey(None, id, modifiers(s), u32::from(vk)) }.is_ok()
        });
        if ok {
            registered.push(id);
        } else {
            taken.push(*s);
        }
    }
    let unregister = |ids: &[i32]| {
        for id in ids {
            // SAFETY: each id was registered by this thread.
            let _ = unsafe { UnregisterHotKey(None, *id) };
        }
    };
    if !taken.is_empty() {
        unregister(&registered);
        let _ = ready.send(Err(taken));
        return;
    }
    // SAFETY: plain call.
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
    // SAFETY: `msg` is valid for each call; the loop ends on WM_QUIT (0) or an error (-1).
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if msg.message == WM_HOTKEY {
            let trigger = msg
                .wParam
                .0
                .checked_sub(1)
                .and_then(|i| bindings.get(i))
                .map(|(_, t)| *t);
            if let Some(t) = trigger {
                on_trigger(t);
            }
        }
    }
    unregister(&registered);
}
