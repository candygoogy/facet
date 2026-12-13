//! Starting the windows helper, `facet-ui.exe`, for `facet.exe home` and `facet.exe settings`:
//! the Start menu and the tray then have one entry point.
//!
//! The helper stays a while after its last window closes, so it often runs
//! already: its window is then asked of it directly, through its single instance, as a later
//! launch of it would ask, and no process is started. A process starts only when no copy
//! runs, or the running one cannot be reached.

use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, PoisonError};

use snip_win::WinError;
use tracing::{debug, warn};
use windows::Win32::Foundation::E_FAIL;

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
/// [`UiWindow::Warm`] and [`UiWindow::Cool`] (the tray menu opening and closing) are handed
/// on in order on a thread of their own ([`ahead`]), so the caller never waits for the helper.
/// A window waits for the hand-over, or the start, and fails with it: for `facet.exe home`
/// and `facet.exe settings`, whose exit code tells. Core asks with [`start_ui_queued`].
pub fn start_ui(window: UiWindow) -> Result<(), WinError> {
    let instance = snip_ipc::ui_instance(data_dir().as_deref());
    if matches!(window, UiWindow::Warm | UiWindow::Cool) {
        return ahead(window, instance);
    }
    hand_on_to(window, &instance)
}

/// [`start_ui`] for Core: every word, windows too, is handed on on [`ahead`]'s thread, in the
/// order asked, so Core's UI thread (a tray menu's or an editor menu's click, their fades,
/// the card and toast animating) never waits for a process to start (5 to 30 ms) or for the
/// running helper's thread to take the word. The right to the foreground is the process's,
/// so that thread hands it on as the UI thread would. Fails only when the thread cannot
/// start; the hand-over's own failure is logged there.
pub fn start_ui_queued(window: UiWindow) -> Result<(), WinError> {
    ahead(window, snip_ipc::ui_instance(data_dir().as_deref()))
}

/// Hands `word` to the helper of single instance `instance` ([`hand_on`]), with the real
/// forward, grant and start.
fn hand_on_to(word: UiWindow, instance: &str) -> Result<(), WinError> {
    let words = [word.word().to_owned()];
    hand_on(
        word,
        || snip_win::forward_to_running(instance, &words),
        || snip_win::allow_foreground(ASFW_ANY),
        || spawn(word),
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

/// The thread that hands words on ([`start_ui_queued`], and `warm` and `cool` of
/// [`start_ui`]), started with the first; it then waits for the next word (no wake while
/// none comes).
static AHEAD: Mutex<Option<Sender<(UiWindow, String)>>> = Mutex::new(None);

/// Queues `word` for the helper of single instance `instance` on [`AHEAD`]'s thread, in
/// the order asked: a `cool` never overtakes the `warm` it answers.
fn ahead(word: UiWindow, instance: String) -> Result<(), WinError> {
    let mut sender = AHEAD.lock().unwrap_or_else(PoisonError::into_inner);
    let queued = match sender.as_ref() {
        Some(tx) => tx.send((word, instance)).map_err(|e| e.0),
        None => Err((word, instance)),
    };
    let Err(job) = queued else {
        return Ok(());
    };
    let (tx, rx) = mpsc::channel::<(UiWindow, String)>();
    std::thread::Builder::new()
        .name("facet-ui-ahead".into())
        .spawn(move || {
            while let Ok((word, instance)) = rx.recv() {
                if let Err(e) = hand_on_to(word, &instance) {
                    warn!(?word, "facet-ui: cannot hand it on: {e}");
                }
            }
        })
        .map_err(|_| WinError::new("facet-ui: start the warm-up thread", E_FAIL.0))?;
    let _ = tx.send(job);
    *sender = Some(tx);
    Ok(())
}

/// Hands `word` on: `forward` hands it to the running helper. `warm` starts one with
/// `spawn` when none runs (or it is not reached); `cool` never starts one, since a helper
/// that does not run holds no GPU; a window starts one too, after `grant` has handed on this
/// program's right to the foreground ([`in_front`]).
fn hand_on(
    word: UiWindow,
    forward: impl FnOnce() -> Result<bool, WinError>,
    grant: impl FnOnce(),
    spawn: impl FnOnce() -> Result<(), WinError>,
) -> Result<(), WinError> {
    match word {
        UiWindow::Cool => {
            let reached = forward()?;
            debug!(reached, "facet-ui: cool");
            Ok(())
        }
        UiWindow::Warm => open(forward, spawn),
        UiWindow::Home | UiWindow::Settings | UiWindow::FirstRun => {
            open(forward, || in_front(grant, spawn))
        }
    }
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
    snip_win::test_var_os!(crate::app::DATA_DIR_VAR)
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
    fn warm_reaches_a_running_helper_or_starts_one_and_cool_never_starts_one() {
        for (word, runs, starts) in [
            (UiWindow::Warm, true, false),
            (UiWindow::Warm, false, true),
            (UiWindow::Cool, true, false),
            (UiWindow::Cool, false, false),
        ] {
            let forwarded = Cell::new(false);
            let spawned = Cell::new(false);
            let handed = hand_on(
                word,
                || {
                    forwarded.set(true);
                    Ok(runs)
                },
                || panic!("{word:?} hands on no right to the foreground"),
                || {
                    spawned.set(true);
                    Ok(())
                },
            );
            assert!(handed.is_ok());
            assert!(
                forwarded.get(),
                "{word:?} is offered to a running copy first"
            );
            assert_eq!(spawned.get(), starts, "{word:?}, running: {runs}");
        }
    }

    /// A window (home, settings, first run) goes to the running helper as it is, or starts
    /// one after handing on the right to the foreground; a start that fails is reported.
    #[test]
    fn a_window_reaches_a_running_helper_or_starts_one_in_front() {
        for word in [UiWindow::Home, UiWindow::Settings, UiWindow::FirstRun] {
            for runs in [Ok(true), Ok(false), Err(failed())] {
                let starts = !matches!(runs, Ok(true));
                let steps = std::cell::RefCell::new(Vec::new());
                let handed = hand_on(
                    word,
                    || {
                        steps.borrow_mut().push("forward");
                        runs
                    },
                    || steps.borrow_mut().push("grant"),
                    || {
                        steps.borrow_mut().push("start");
                        Ok(())
                    },
                );
                assert!(handed.is_ok());
                let want: &[&str] = if starts {
                    &["forward", "grant", "start"]
                } else {
                    &["forward"]
                };
                assert_eq!(*steps.borrow(), want, "{word:?}, running: {runs:?}");
            }
            let failed_start = hand_on(word, || Ok(false), || {}, || Err(failed()));
            assert!(failed_start.is_err(), "{word:?}");
        }
    }
}
