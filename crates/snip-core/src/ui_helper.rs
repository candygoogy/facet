//! Starting the windows helper, `facet-ui.exe`, for `facet.exe home` and `facet.exe settings`:
//! the Start menu and the tray then have one entry point.
//!
//! The helper stays a while after its last window closes, so it often runs
//! already: its window is then asked of it directly, through its single instance, as a later
//! launch of it would ask, and no process is started. A process starts only when no copy
//! runs, or the running one cannot be reached.

use std::path::PathBuf;
use std::time::Duration;

use snip_win::WinError;
use tracing::{debug, warn};
use windows::Win32::Foundation::E_FAIL;

use crate::app::DATA_DIR_VAR;
use crate::command::UiWindow;

/// The helper's file name, beside facet.exe.
const HELPER: &str = "facet-ui.exe";

/// The helper in facet.exe's own folder. Never a path found elsewhere (the `PATH`, the
/// working folder, a message): only the program installed beside this one is started.
pub fn helper_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(HELPER))
}

/// Opens the helper's `window`: hands it to the running helper, else starts
/// `facet-ui.exe <word>` from facet.exe's folder, detached. The helper is single-instance
/// per window: when it already shows that window, it brings it forward.
///
/// [`UiWindow::Warm`] starts the helper only when none runs, on a thread of its own, so the
/// caller (the tray menu opening) never waits for the process to start.
pub fn start_ui(window: UiWindow) -> Result<(), WinError> {
    let instance = snip_ipc::ui_instance(data_dir().as_deref());
    if window == UiWindow::Warm {
        let started = std::thread::Builder::new()
            .name("facet-ui-warm".into())
            .spawn(move || {
                let running = || !snip_win::wait_for_instance_free(&instance, Duration::ZERO);
                if let Err(e) = warm(running, spawn) {
                    warn!("facet-ui: cannot start it ahead: {e}");
                }
            });
        return started
            .map(drop)
            .map_err(|_| WinError::new("facet-ui: start the warm-up thread", E_FAIL.0));
    }
    let words = [window.word().to_owned()];
    open(
        || snip_win::forward_to_running(&instance, &words),
        || in_front(|| snip_win::allow_foreground(ASFW_ANY), || spawn(window)),
    )
}

/// `AllowSetForegroundWindow`'s "any process": the helper about to start has no process id
/// yet.
const ASFW_ANY: u32 = u32::MAX;

/// Starts a helper whose window must come to the front: `grant` first hands on this
/// program's right to the foreground (which a launch from the Start menu or a key, or the
/// tray menu's click, gave it), then `start` starts the helper. A process started by one
/// that only holds the right, without a window in front, doesn't inherit it; handed on
/// first, the right lasts until the user's next input.
fn in_front<T>(grant: impl FnOnce(), start: impl FnOnce() -> T) -> T {
    grant();
    start()
}

/// `warm`: starts the helper with `spawn` unless `running` says a copy runs, which needs no
/// warming.
fn warm(
    running: impl FnOnce() -> bool,
    spawn: impl FnOnce(UiWindow) -> Result<(), WinError>,
) -> Result<(), WinError> {
    if running() {
        debug!("facet-ui: runs already, nothing to warm");
        return Ok(());
    }
    spawn(UiWindow::Warm)
}

/// Opens a window: `forward` hands it to the running helper (`Ok(false)` when none runs),
/// and `spawn` starts one when none runs or the running one could not be reached.
fn open(
    forward: impl FnOnce() -> Result<bool, WinError>,
    spawn: impl FnOnce() -> Result<(), WinError>,
) -> Result<(), WinError> {
    match forward() {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(e) => warn!("facet-ui: the running copy was not reached ({e}); starting one"),
    }
    spawn()
}

/// Starts `facet-ui.exe <word>`.
fn spawn(window: UiWindow) -> Result<(), WinError> {
    let exe = helper_path().ok_or(WinError::new("facet-ui: find facet.exe's folder", E_FAIL.0))?;
    snip_win::relaunch(&exe, &[window.word()])
}

/// The data folder `SNIP_DATA_DIR` names, which the helper inherits and names its single
/// instance after; `None` for the user's own.
fn data_dir() -> Option<PathBuf> {
    std::env::var_os(DATA_DIR_VAR)
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn failed() -> WinError {
        WinError::new("test", E_FAIL.0)
    }

    #[test]
    fn a_running_helper_gets_the_window_and_no_process_starts() {
        let spawned = Cell::new(false);
        let opened = open(
            || Ok(true),
            || {
                spawned.set(true);
                Ok(())
            },
        );
        assert!(opened.is_ok());
        assert!(!spawned.get());
    }

    #[test]
    fn a_process_starts_when_none_runs_or_the_running_one_is_not_reached() {
        for forward in [Ok(false), Err(failed())] {
            let spawned = Cell::new(false);
            let opened = open(
                || forward,
                || {
                    spawned.set(true);
                    Ok(())
                },
            );
            assert!(opened.is_ok());
            assert!(spawned.get(), "{forward:?}");
        }
        // A start that fails is the caller's to report.
        assert!(open(|| Ok(false), || Err(failed())).is_err());
    }

    #[test]
    fn the_right_to_the_foreground_is_handed_on_before_the_helper_starts() {
        let steps = std::cell::RefCell::new(Vec::new());
        in_front(
            || steps.borrow_mut().push("grant"),
            || steps.borrow_mut().push("start"),
        );
        assert_eq!(*steps.borrow(), ["grant", "start"]);
    }

    #[test]
    fn warm_starts_the_helper_only_when_none_runs() {
        let asked = Cell::new(None);
        let spawn = |w| {
            asked.set(Some(w));
            Ok(())
        };
        assert!(warm(|| true, spawn).is_ok());
        assert_eq!(asked.get(), None, "a running copy is left alone");
        assert!(warm(|| false, spawn).is_ok());
        assert_eq!(asked.get(), Some(UiWindow::Warm));
    }
}
