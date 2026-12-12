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
pub use machine::{DUMMY_VK, Decision, KeyEvent, KeyMachine, OverlayKey, Trigger};
pub use watchdog::Watchdog;
pub(crate) use watchdog::foreground_is_elevated;
