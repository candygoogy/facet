//! Keys: the decision logic, the low-level hook for the Win shortcuts and PrtScn, normal hotkeys for
//! the rest, the watchdog that keeps the hook alive, and the settings window's key capture.

mod capture;
mod hook;
mod hotkey;
mod machine;
mod watchdog;

pub use capture::KeyCapture;
pub(crate) use hook::send_own_key;
pub use hook::{HookEvent, KeyRouting, KeyboardHook, remove_keyboard_hooks};
pub use hotkey::HotKeys;
pub use machine::{DUMMY_VK, Decision, KeyEvent, KeyMachine, OverlayKey, Trigger, is_modifier};
pub use watchdog::Watchdog;
pub(crate) use watchdog::window_elevation;

fn wait_ready<E>(
    ready: std::sync::mpsc::Receiver<Result<u32, E>>,
    thread: std::thread::JoinHandle<()>,
    ended: impl FnOnce() -> E,
) -> Result<(u32, std::thread::JoinHandle<()>), E> {
    let error = match ready.recv() {
        Ok(Ok(id)) => return Ok((id, thread)),
        Ok(Err(error)) => error,
        Err(_) => {
            let _ = thread.join();
            return Err(ended());
        }
    };
    let _ = thread.join();
    Err(error)
}
