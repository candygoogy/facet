//! facet.exe: the always-running Core program.
//!
//! `snip [capture [rectangle|window|full-screen|freeform] [--delay 3|5|10] | pause | resume |
//! quit | home | settings | screenclip on|off|status | --uri <ms-screenclip link> |
//! uninstall-cleanup]`. `home` and `settings` start the windows helper, `facet-ui.exe`, from
//! this program's folder with the same word, and exit; they need no Core. With no argument
//! it starts Core, or does nothing if Core runs. While Core runs, a later launch sends `capture`,
//! `open`, `pause`, `resume`, `quit` and `screenclip on|off` over Core's named pipe and exits
//! once Core has answered. Only commands allowed by `window_may_carry`, including `--uri`,
//! may go through the single-instance window instead.
//! `screenclip status` only prints where the "Always use this tool for
//! Win+Shift+S" switch stands; `screenclip on|off` prints it once Core has applied it.
//! `--uri` is what Windows runs for an `ms-screenclip:` link once snip handles them.
//! `uninstall-cleanup` is what the uninstaller runs first: it ends the running Core and puts
//! back every Windows setting the journal records (see [`uninstall_cleanup`]).
//!
//! The settings file is `%APPDATA%\Facet\settings.toml`, the journal and the logs are in
//! `%LOCALAPPDATA%\Facet`. With `SNIP_DATA_DIR` set, all three live in that folder, and the
//! single instance and the pipe are per folder, so a test copy runs beside the user's own.
//! A start that finds the folders of the copy installed under the working name (`...\snip`)
//! moves them first and takes that copy's journal over: see "The start-up order" in
//! [`main`] and [`snip_win::legacy`].
//! On a fresh install (no settings file, no `logs` folder) Core takes no key and changes no
//! Windows setting until "Done" on the first-run page, `facet-ui.exe first-run`, which it
//! starts.
//!
//! When Core crashes (a panic nothing catches, a Windows exception nothing handles) it writes
//! the reason to `logs\panic.log`, removes its keyboard hook, and starts `snip --restarted`
//! unless the loop guard (`restarts.txt` in the data folder) counts 3 restarts in the last 5
//! minutes or in one chain of failed starts. Then it stays down. A `--restarted` start
//! shows nothing to the user.

#![windows_subsystem = "windows"]

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use snip_core::logging::CrashLog;
use snip_core::{
    App, Command, Options, Switch, USAGE, UiWindow, cleanup, cli_error_message, core_pipe_name,
    keep_ipc, logging, parse_command, ran_before, request_for, start_ui, system_store,
    test_registry, video_helper_path, warm_capture_sound, window_may_carry,
};
use snip_ipc::{IpcError, Reply, Request, data_dir_instance};
use snip_win::legacy::{self, FolderMove};
use snip_win::screenclip::{self, AlwaysStatus};
use snip_win::{
    Launch, RestartGuard, end_instance, end_programs_at, install_crash_handlers, open_address,
    print_to_console, relaunch, remove_keyboard_hooks, show_error as message, single_instance,
    try_claim_instance, wait_for_instance_free,
};
use tracing::{error, info, info_span, warn};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowExW};
use windows::core::{PCWSTR, w};

/// The argument of a start after a crash, taken off before the command is read.
const RESTARTED: &str = "--restarted";
/// How long a restarted Core waits for the copy that crashed to end.
const RESTART_WAIT: Duration = Duration::from_secs(5);
/// The loop guard's file, in the data folder.
const RESTARTS_FILE: &str = "restarts.txt";
/// Startup time never counts towards a healthy run.
static READY: OnceLock<Instant> = OnceLock::new();
/// How long a later launch waits for Core's answer over the pipe.
const PIPE_TIMEOUT_MS: u32 = 5000;
/// How long `facet open <file>` waits for Core to decode a large picture and open the editor.
const OPEN_PIPE_TIMEOUT_MS: u32 = 30_000;
/// How long to wait for Core before cancelling the uninstall.
const QUIT_WAIT: Duration = Duration::from_secs(5);
/// Cleanup exit codes understood by installer/snip.iss.
const STILL_RUNNING: u8 = 11;
const SETTINGS_OPEN: u8 = 12;
/// How often `uninstall-cleanup` retries when Core restarts.
const CLEANUP_TRIES: usize = 3;
/// How long `uninstall-cleanup` waits after putting everything back for a Core that is
/// about to take the instance (one restarted after a crash polls every 20 ms).
const RESTART_SETTLE: Duration = Duration::from_millis(300);
/// Grace period for a finishing recording or a prewarmed video helper.
const HELPER_WAIT: Duration = Duration::from_secs(2);
/// Set to 1, a test copy's `uninstall-cleanup` ends the video helper beside it as the installed
/// program's does. A test copy otherwise leaves it: other tests run
/// `facet-video.exe` from the same folder. Read only with the `test-hooks` feature.
#[cfg(feature = "test-hooks")]
const END_HELPERS_VAR: &str = "SNIP_TEST_END_HELPERS";
/// Core's program files: only a process of one of these names is awaited. `snip.exe` is the
/// copy installed under the working name, which an upgrade may find still running.
const CORE_IMAGES: [&str; 2] = ["facet.exe", "snip.exe"];
/// Set once Core's loop has ended (`snip quit`, the session ending): a crash while it shuts
/// down is logged, and Core is not started again against the user's wish.
static QUITTING: AtomicBool = AtomicBool::new(false);

/// Setup always starts Core. Only the exact installed version can reopen
/// Home, and the request never follows a crash restart or a forwarded launch.
fn take_update(args: &mut Vec<String>, restarted: bool) -> bool {
    let [word] = args.as_slice() else {
        return false;
    };
    if !word.starts_with("--after-update=") {
        return false;
    }
    let show = !restarted && word == UiWindow::Updated.word();
    args.clear();
    show
}

/// Only shell launches may wait for the taskbar menu. Settings starts
/// the helper directly, without starting Core or showing Home first.
fn prepare_launch(
    command: Command,
    before: impl FnOnce(&snip_core::shell_launch::Action) -> Result<(), &'static str>,
) -> Result<Command, &'static str> {
    if let Command::Shell(action) = &command {
        before(action)?;
        if *action == snip_core::shell_launch::Action::Task(snip_win::taskbar::Task::Settings) {
            return Ok(Command::Window(UiWindow::Settings));
        }
    }
    Ok(command)
}

fn main() -> ExitCode {
    snip_win::mark_test_hooks!();
    // Windows' own error boxes stay away (Microsoft's advice for every program): a helper
    // that cannot load, e.g. facet-video.exe on an N edition without mfplat.dll, would
    // otherwise show "MFPlat.DLL was not found" before Facet's own message. Children
    // inherit the mode.
    // SAFETY: a plain call setting this process's error mode.
    unsafe {
        windows::Win32::System::Diagnostics::Debug::SetErrorMode(
            windows::Win32::System::Diagnostics::Debug::SEM_FAILCRITICALERRORS,
        );
    }
    let Ok(mut args) = std::env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect::<Result<Vec<_>, _>>()
    else {
        message("Facet couldn’t read the file name. Rename the file and try again");
        return ExitCode::FAILURE;
    };
    if let Some(status) = snip_ocr::worker_main(&args) {
        return status;
    }
    // Setup can run after [Run] has already started Core. Registration is
    // local to this exact invocation, before the instance or data folder.
    if args == [snip_core::shell_setup::INSTALL] {
        return match std::env::current_exe() {
            Ok(exe) if snip_core::shell_setup::install(&exe).is_ok() => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        };
    }
    let restarted = args.first().is_some_and(|a| a == RESTARTED);
    if restarted {
        args.remove(0);
    }
    #[cfg(feature = "crash-test")]
    let crash_test = match crash_test::take(&mut args) {
        Ok(kind) => kind,
        Err(e) => {
            message(&e);
            return ExitCode::from(2);
        }
    };
    let after_update = take_update(&mut args, restarted);
    // Like --restarted, this is local to this launch and never forwarded.
    let silent_cleanup = args == ["uninstall-cleanup", "--silent"];
    if silent_cleanup {
        args.pop();
    }
    let command = match parse_command(&args) {
        Ok(Command::Open(path)) => {
            // Resolve relative paths against this CLI launch's working directory, not Core's.
            let resolved = std::path::absolute(&path).unwrap_or(path);
            Command::Open(resolved)
        }
        Ok(c) => match prepare_launch(c, snip_core::shell_launch::Action::before_launch) {
            Ok(command) => command,
            Err(why) => {
                message(why);
                return ExitCode::FAILURE;
            }
        },
        Err(e)
            if args
                .first()
                .is_some_and(|s| matches!(s.as_str(), "--task" | "--open-with")) =>
        {
            message(&e);
            return ExitCode::from(2);
        }
        // A link comes from outside: its text is never shown back.
        Err(e) if args.first().is_some_and(|a| a == "--uri") => {
            print_to_console(&format!("facet: {e}\n"));
            return ExitCode::from(2);
        }
        Err(e) => {
            message(&format!("{e}\n\n{USAGE}"));
            return ExitCode::from(2);
        }
    };
    if command == Command::Screenclip(Switch::Status) {
        print_switch();
        return ExitCode::SUCCESS;
    }
    if let Command::Window(window) = command {
        // The helper needs no Core: the home window starts Core itself when it is needed.
        return match start_ui(window) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                if !restarted {
                    message(&format!("Facet could not open its window: {e}"));
                }
                ExitCode::FAILURE
            }
        };
    }
    let Some(mut folders) = Folders::find() else {
        if !restarted && !silent_cleanup {
            message("Facet could not find its folders (APPDATA and LOCALAPPDATA are not set).");
        }
        return ExitCode::FAILURE;
    };
    let instance = folders.instance.clone();
    if command == Command::UninstallCleanup {
        return uninstall_cleanup(&folders, silent_cleanup);
    }
    let guard = match launch(&instance, &args, &command, restarted, send_to_core) {
        Ok(guard) => guard,
        Err(code) => return code,
    };
    if command == Command::Quit {
        // Nothing runs that could be ended.
        return ExitCode::SUCCESS;
    }
    // Windows' contrast theme, read once here (only for the process that actually runs Core,
    // not forwarded CLI / `--uri` launches that exit right after `single_instance`) and again
    // only on its change messages.
    snip_render::contrast::refresh();
    // ---------- The start-up order ----------
    // 1. The folders. Holding the instance, so no other Core runs (an old snip.exe Core
    //    shares it): the folders of the copy named snip become Facet's, BEFORE anything
    //    reads the data folder. `ran_before` below looks for its `logs`, and
    //    `App::start_with` opens the journal in it; a Core that found no folder would take
    //    the upgrade for a fresh install. Two metadata calls when there is nothing to move.
    //    The log is not open yet: the outcomes are logged once it is.
    let moves = folders.settle();
    let (settings_path, data_dir) = (folders.settings_file, folders.data_dir);
    // 2. Before the log makes its folder: an earlier run's logs tell an existing install
    //    without a settings file from a fresh one.
    let ran_before = ran_before(&data_dir);
    let logs_dir = data_dir.join("logs");
    let _log = logging::init(&logs_dir);
    logging::log_panics(&logs_dir);
    log_moves(&moves);
    // 3. `App::start_with` opens the journal and takes snip's entries over
    //    (`snip_win::legacy::reconcile`) BEFORE `apply_system` writes any Windows setting.
    restart_after_crash(&data_dir, &logs_dir, restarted);
    if restarted {
        info!("Core restarted after a crash");
    }
    // Full speed on hybrid processors on battery, also while no window shows (S2).
    if let Err(e) = snip_win::opt_out_of_power_throttling() {
        warn!("power throttling: cannot opt out ({e})");
    }
    // Before any swap chain: on a Dynamic Refresh Rate display (60/120 Hz) a drag's frames
    // follow the boosted clock (`snip_render::ClockBoost`) instead of a steady 60 Hz. The
    // vblank guard measures the refreshes it sees, so it follows the rate either way; on
    // other displays nothing changes.
    let unvirtualized = snip_render::disable_vblank_virtualization();
    info!(unvirtualized, "vblank virtualization");
    let mut options = Options::core();
    options.ran_before = ran_before;
    // A start after a crash shows nothing; the first-run page waits for the next start.
    options.first_run_page = !restarted && !matches!(command, Command::Shell(_));
    let windows = options.windows;
    let mut app = match App::start_with(settings_path, data_dir, options) {
        Ok(app) => app,
        Err(e) => {
            error!("start failed: {e}");
            if !restarted {
                message(&format!("Facet could not start: {e}"));
            }
            return ExitCode::FAILURE;
        }
    };
    let _ = READY.set(Instant::now());
    // After the overlay's warm-up (in `App::start_with`), on a thread of its own, which then
    // starts the copy threads, the clipboard's and, with the sound on, the sound's.
    if windows {
        preload_uia(app.settings().screenshots.sound);
    }
    #[cfg(feature = "crash-test")]
    if let Some(kind) = crash_test {
        crash_test::arm(kind, app.handle());
    }
    // Tried again in the background while it cannot listen.
    let server = keep_ipc(Arc::new(app.handle()));
    guard.on_args(app.command_sender());
    if after_update && app.first_run_done() {
        app.on_command(Command::Window(UiWindow::Updated));
    }
    let print_switch_after = matches!(command, Command::Screenclip(_));
    // A plain start has done its work: the first-run page, if due, opened with Core. Only
    // a later launch's plain start opens it again.
    if command != Command::Start {
        app.on_command(command);
    }
    if print_switch_after {
        print_switch();
    }
    app.run();
    QUITTING.store(true, Ordering::Release);
    info!("Core ended");
    let ended = Instant::now();
    // The App first: a request still waiting for it is then answered as Core closing, and
    // the server's connections end.
    drop(app);
    let app_ms = ended.elapsed().as_millis() as u64;
    drop(server);
    let all_ms = ended.elapsed().as_millis() as u64;
    info!(app_ms, all_ms, "Core let go");
    drop(guard);
    ExitCode::SUCCESS
}

/// Only the first copy continues into Core. Later copies exit with the outcome of delivery.
fn launch(
    instance: &str,
    args: &[String],
    command: &Command,
    restarted: bool,
    mut send: impl FnMut(&Request, &Command) -> Option<ExitCode>,
) -> Result<snip_win::InstanceGuard, ExitCode> {
    let request = request_for(command);
    if let Some(request) = &request
        && let Some(code) = send(request, command)
    {
        return Err(code);
    }
    if restarted {
        // The copy that crashed started this one and is ending.
        let _ = wait_for_instance_free(instance, RESTART_WAIT);
    }
    let result = if let Some(request) = &request
        && !window_may_carry(command)
    {
        // A free-instance check would race another cold start. Claim it directly or
        // keep trying the resolved request while the winner starts its pipe.
        let started = Instant::now();
        loop {
            match try_claim_instance(instance) {
                Ok(Some(guard)) => return Ok(guard),
                Ok(None) => {}
                Err(e) => break Err(e),
            }
            let delay = pipe_poll(started.elapsed());
            if delay.is_zero() {
                if matches!(command, Command::Shell(_)) {
                    message("Facet is busy or closing. Try again in a moment");
                } else {
                    print_to_console("Facet did not answer\n");
                }
                return Err(ExitCode::FAILURE);
            }
            std::thread::sleep(delay);
            if let Some(code) = send(request, command) {
                return Err(code);
            }
        }
    } else {
        single_instance(instance, args)
    };
    match result {
        Ok(Launch::Forwarded) => Err(ExitCode::SUCCESS),
        Ok(Launch::First(guard)) => Ok(guard),
        Err(e) => {
            // If a plain start raced or could not see the running copy's message window
            // (for example across desktops or tokens), check whether Core's IPC pipe is
            // healthy before surfacing a startup error.
            if *command == Command::Start
                && send(&Request::Status, &Command::Start) == Some(ExitCode::SUCCESS)
            {
                return Err(ExitCode::SUCCESS);
            }
            if !restarted {
                message(&format!("Facet could not start: {e}"));
            }
            Err(ExitCode::FAILURE)
        }
    }
}

fn shell_send_error(error: IpcError) -> &'static str {
    match error {
        IpcError::TooLarge => "The file path is too long. Try a shorter name or folder",
        _ => "Facet is busy or closing. Try again in a moment",
    }
}

/// Sends a later launch's `request` to the running Core over its pipe, and returns how the
/// launch ends. `None` when no Core listens there that this launch trusts (none runs, or one
/// is still starting): the launch then goes on as before, starting Core or handing it the
/// command line. A launch from an administrator terminal reaches a Core that runs normally,
/// and hears only whether it took the request ([`snip_ipc::send_command`]).
///
/// Core gets this launch's right to bring a window to the front first, as the command
/// line's forwarding gives it: a capture's overlay must take the focus.
fn send_to_core(request: &snip_ipc::Request, command: &Command) -> Option<ExitCode> {
    let _ipc_span = info_span!("ipc").entered();
    let name = core_pipe_name().ok()?;
    let allow_front = |pid| {
        // SAFETY: plain call; it fails harmlessly when this launch holds no such right.
        let _ = unsafe { AllowSetForegroundWindow(pid) };
    };
    let timeout = if matches!(command, Command::Open(_)) {
        OPEN_PIPE_TIMEOUT_MS
    } else {
        PIPE_TIMEOUT_MS
    };
    match snip_ipc::send_command(&name, request, timeout, allow_front) {
        Err(IpcError::NoServer) => None,
        Ok(Reply::Refused { reason }) if matches!(command, Command::Shell(_)) => {
            message(if reason.is_empty() {
                "Facet couldn’t do that"
            } else {
                &reason
            });
            Some(ExitCode::FAILURE)
        }
        Err(error) if matches!(command, Command::Shell(_)) => {
            message(shell_send_error(error));
            Some(ExitCode::FAILURE)
        }
        Ok(Reply::OpenFailed { error }) => {
            if let Command::Open(path) = command {
                print_to_console(&format!("facet: {}\n", cli_error_message(path, &error)));
            } else {
                print_to_console("facet: couldn't open picture\n");
            }
            Some(ExitCode::FAILURE)
        }
        Ok(Reply::Refused { reason }) if reason.is_empty() => {
            print_to_console("facet: Facet did not do that\n");
            Some(ExitCode::FAILURE)
        }
        Ok(Reply::Refused { reason }) => {
            print_to_console(&format!("facet: {reason}\n"));
            Some(ExitCode::FAILURE)
        }
        Ok(_) => {
            if let Command::Screenclip(_) = command {
                print_switch();
            }
            Some(ExitCode::SUCCESS)
        }
        Err(e) => {
            print_to_console(&format!("Facet did not answer ({e:?})\n"));
            Some(ExitCode::FAILURE)
        }
    }
}

/// A second launch can reach the instance before its pipe is listening.
/// Match the Settings client's quick retries during those first 200 ms.
/// Keep the old pace for a slow start and never sleep past the budget.
fn pipe_poll(elapsed: Duration) -> Duration {
    let quick = Duration::from_millis(200);
    if elapsed < quick {
        (quick - elapsed).min(Duration::from_millis(20))
    } else {
        Duration::from_millis(u64::from(PIPE_TIMEOUT_MS))
            .saturating_sub(elapsed)
            .min(Duration::from_millis(100))
    }
}

/// `uninstall-cleanup`: ask Core and Settings to quit. Once both exit, close the recording
/// helper beside this program ([`end_video_helper`]), then put back
/// every Windows setting the journals in `journal_dirs` record and remove the keys Facet
/// and the copy named snip created ([`cleanup::undo_system_changes`]), and what Windows
/// keeps about them by itself ([`cleanup::remove_windows_records`]).
/// `journal_dirs` is Facet's data folder, then snip's while it is still there (a Facet that
/// never started, or one whose folder could not be moved): restored in that order, so where
/// both journals name a setting, snip's original is what stays.
///
/// A Core that started meanwhile (a restart after a crash, a home window asking for Core)
/// takes the instance first thing, before it changes a setting; if the instance is held
/// again afterwards, that Core is asked to quit and everything put back again, up to
/// [`CLEANUP_TRIES`] times. If Windows still opens `ms-screenclip:` links in snip, Default
/// apps opens so the user can choose Snipping Tool again, unless uninstall is silent.
///
/// Writes no log and creates nothing in the data folders. Safe to run again. Fails (and the
/// uninstaller keeps the journal) when Core cannot be ended, keeps coming back, or a setting
/// does not take.
fn uninstall_cleanup(folders: &Folders, silent: bool) -> ExitCode {
    let instance = &folders.instance;
    let dir = snip_win::test_var_os!(snip_core::DATA_DIR_VAR).filter(|d| !d.is_empty());
    let ui = snip_ipc::ui_instance(dir.as_deref().map(Path::new));
    let test = test_registry().is_some();
    // As in snip-video's link::instance_name. A silent uninstall never terminates a clip.
    let video = dir.as_deref().map_or_else(
        || "snip-video".to_owned(),
        |d| format!("snip-video-{}", data_dir_instance(Path::new(d))),
    );
    // Other tests run the video helper from the same folder.
    let end_helpers = !test || snip_win::test_var_os!(END_HELPERS_VAR).is_some_and(|v| v == "1");
    let mut store = system_store();
    // Windows keys the tray icon's settings by this path: the installed program's.
    let exe = std::env::current_exe().ok();
    let mut handler_removed = false;
    for _ in 0..CLEANUP_TRIES {
        if let Err(code) = prepare_removal(
            instance,
            &ui,
            &video,
            silent,
            QUIT_WAIT,
            clip_window_open,
            quit_core,
        ) {
            return ExitCode::from(code);
        }
        // Interactive removal can end a lingering helper once its clips are closed.
        if !silent && end_helpers && !end_video_helper() {
            return ExitCode::from(STILL_RUNNING);
        }
        let mut undone = cleanup::Undone {
            always: AlwaysStatus::Off,
            handler_removed: false,
        };
        for dir in folders.journal_dirs() {
            match cleanup::undo_system_changes(&dir, store.as_mut()) {
                Ok(u) => {
                    undone.handler_removed |= u.handler_removed;
                    // The last one looked at the store as it is now.
                    undone.always = u.always;
                }
                Err(e) => {
                    print_to_console(&format!("facet: a Windows setting was not put back: {e}\n"));
                    return ExitCode::FAILURE;
                }
            }
        }
        if let Some(exe) = &exe {
            cleanup::remove_windows_records(exe, store.as_mut());
        }
        // A copy restarted after a crash waits for the instance and takes it at once.
        std::thread::sleep(RESTART_SETTLE);
        handler_removed |= undone.handler_removed;
        if wait_for_instance_free(instance, Duration::ZERO)
            && wait_for_instance_free(&ui, Duration::ZERO)
            && wait_for_instance_free(&video, Duration::ZERO)
        {
            let clean = if test {
                Some(true)
            } else {
                exe.as_deref()
                    .and_then(|path| snip_core::shell_setup::uninstall(path).ok())
            };
            let Some(clean) = clean else {
                print_to_console(
                    "facet: Windows could not remove the shortcuts. Try uninstalling again.\n",
                );
                return ExitCode::FAILURE;
            };
            finish_cleanup(&undone.always, handler_removed, test, silent);
            // Setup logs 13 as a warning and continues removing the program.
            return ExitCode::from(if clean { 0 } else { 13 });
        }
    }
    print_to_console("facet: Facet keeps starting again; not every setting may be back\n");
    ExitCode::FAILURE
}

/// What the user and the shell hear once every setting is back. A test copy's store is not
/// where Windows looks: the shell and Settings stay out of it.
fn finish_cleanup(always: &AlwaysStatus, handler_removed: bool, test: bool, silent: bool) {
    if handler_removed && !test {
        screenclip::associations_changed();
    }
    if let AlwaysStatus::NeedsUserStep(step) = always {
        print_to_console(&format!("facet: {step}\n"));
        if !test && !silent && open_address(screenclip::DEFAULT_APPS_PAGE).is_err() {
            print_to_console("facet: cannot open Default apps\n");
        }
    }
    print_to_console("facet: every Windows setting Facet changed is back as it was\n");
}

/// The helper can also be prewarmed or finishing a recording. Only a clip has
/// this top-level window, including while its first frame loads (snip-video's ClipWindow).
fn clip_window_open() -> bool {
    // SAFETY: static class name, no window title requested.
    unsafe { FindWindowExW(None, None, w!("FacetClipWindow"), PCWSTR::null()) }.is_ok()
}

/// Check for clips before closing either application. The recording helper
/// may need Core to quit before it can finish. Settings drains its own writes.
fn prepare_removal(
    instance: &str,
    ui: &str,
    video: &str,
    silent: bool,
    ui_wait: Duration,
    clip_open: impl Fn() -> bool,
    quit: impl FnOnce(&str) -> bool,
) -> Result<(), u8> {
    if !wait_for_instance_free(video, Duration::ZERO) && clip_open() {
        return Err(STILL_RUNNING);
    }
    if !wait_for_instance_free(instance, Duration::ZERO) && !quit(instance) {
        print_to_console("facet: Facet is still running\n");
        return Err(STILL_RUNNING);
    }
    if !wait_for_instance_free(ui, Duration::ZERO) {
        let start = Instant::now();
        // A helper still starting may not have its message window yet.
        let _ = single_instance(ui, &["uninstall".to_owned()]);
        // Older helpers accept the message but ignore the word.
        if !end_instance(
            ui,
            &["facet-ui.exe", "snip-ui.exe"],
            ui_wait.saturating_sub(start.elapsed()),
        ) {
            print_to_console("facet: Facet settings are still open\n");
            return Err(SETTINGS_OPEN);
        }
    }
    let video_gone = wait_for_instance_free(video, HELPER_WAIT);
    if !video_gone && (silent || clip_open()) {
        return Err(STILL_RUNNING);
    }
    Ok(())
}

/// Ends every `facet-video.exe` in this session that runs from this program's folder: a
/// recording or a clip window holds a file, and the helper can outlive Core while a clip
/// window is open. A recording ended here keeps its fragmented clip, which still plays.
fn end_video_helper() -> bool {
    let Some(helper) = video_helper_path() else {
        return false;
    };
    let (_, left) = end_programs_at(&helper, HELPER_WAIT);
    if left > 0 {
        print_to_console("facet: the recording helper could not be ended\n");
    }
    left == 0
}

/// Quit acknowledges delivery before the editor asks about unsaved work. Only
/// an actual exit, never that acknowledgement or a timeout, permits removal.
fn quit_core(instance: &str) -> bool {
    let start = Instant::now();
    let answered = core_pipe_name().is_ok_and(|name| {
        let ms = u32::try_from(QUIT_WAIT.as_millis()).unwrap_or(PIPE_TIMEOUT_MS);
        snip_ipc::send_command(&name, &Request::Quit, ms, |_| {}).is_ok()
    });
    if !answered {
        // No pipe yet (Core still starting) or none at all (an older copy): the
        // command line's forwarding. Claiming the instance instead means Core has just ended.
        if let Ok(Launch::First(guard)) = single_instance(instance, &["quit".to_owned()]) {
            drop(guard);
        }
    }
    end_instance(
        instance,
        &CORE_IMAGES,
        QUIT_WAIT.saturating_sub(start.elapsed()),
    )
}

/// A replacement that fails during startup or its first five minutes is still part
/// of the same chain. A manual launch always uses the ordinary sliding window.
fn allow_restart(
    guard: &mut RestartGuard,
    now: u64,
    restarted: bool,
    ready_for: Option<Duration>,
) -> bool {
    if restarted && ready_for.is_none_or(|age| age.as_secs() < snip_win::RESTART_WINDOW_SECS) {
        guard.may_restart_again(now)
    } else {
        guard.may_restart(now)
    }
}

/// Sets up what happens on a crash.
///
/// What the crash handler needs (the guard's file, the log file, this program's path) is
/// opened or found here, so that in the crash it only writes to open files, removes the
/// hook and starts the new copy: the program it runs in may be broken.
fn restart_after_crash(data_dir: &Path, logs_dir: &Path, restarted: bool) {
    let guard = Mutex::new(RestartGuard::open(&data_dir.join(RESTARTS_FILE)));
    let log = CrashLog::open(logs_dir);
    let exe = std::env::current_exe().ok();
    install_crash_handlers(move |reason| {
        log.crashed(reason);
        // First of all, the keys go back to Windows.
        remove_keyboard_hooks();
        if QUITTING.load(Ordering::Acquire) {
            log.outcome("not restarted: Core was quitting");
            return;
        }
        let allowed = guard.try_lock().is_ok_and(|mut g| {
            allow_restart(
                &mut g,
                now_unix(),
                restarted,
                READY.get().map(Instant::elapsed),
            )
        });
        let outcome = match (&exe, allowed) {
            (_, false) => "not restarted: 3 restarts in 5 minutes or in a row (or none recordable)",
            (None, true) => "not restarted: the path of facet.exe is unknown",
            (Some(exe), true) => match relaunch(exe, &[RESTARTED]) {
                Ok(()) => "restarted",
                Err(_) => "not restarted: the new copy could not be started",
            },
        };
        log.outcome(outcome);
    });
}

/// UI Automation's DLL, which facet.exe delay-loads (build.rs).
const UIA_DLL: PCWSTR = w!("uiautomationcore.dll");

/// Loads [`UIA_DLL`] on a background thread and keeps it. Delay-loaded, it no longer slows
/// Core's start; but a UI Automation client (Narrator, Voice Access) asks an overlay window
/// for its tree as soon as it appears, and the DLL must be there by then, not load on the
/// overlay's thread before its first frame. Never waits and never fails the start: a
/// failure is logged, and the DLL then loads at its first use as before. The same thread
/// then starts the copy threads ([`snip_win::start_copy_threads`]), the clipboard's
/// ([`snip_output::start_clipboard_thread`]) and, with `capture_sound` on, the sound's
/// ([`warm_capture_sound`]; with it off nothing is loaded, and a sound switched on later
/// starts its thread at first use).
fn preload_uia(capture_sound: bool) {
    let spawned = std::thread::Builder::new()
        .name("facet-uia-preload".into())
        .spawn(move || {
            let started = Instant::now();
            match load_system_dll(UIA_DLL) {
                Ok(_) => info!(
                    ms = started.elapsed().as_millis() as u64,
                    "UI Automation preloaded"
                ),
                Err(e) => warn!("UI Automation not preloaded: {e}"),
            }
            // Started inside the first large copy, these threads cost it about 45 ms (a
            // fresh thread is slow to start with the graphics drivers loaded); idle, they
            // wait for work at no cost.
            let started = Instant::now();
            snip_win::start_copy_threads();
            info!(
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "copy threads started"
            );
            // Started by the first copy, the clipboard's owner thread and its PNG encoder
            // cost it up to tens of milliseconds, for the same reason.
            let started = Instant::now();
            snip_output::start_clipboard_thread();
            info!(
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "clipboard thread started"
            );
            // Started by the first capture, the sound's thread and winmm's loading cost
            // that capture about 25 ms more than the later ones. Logs its time itself.
            if capture_sound {
                warm_capture_sound();
            }
        });
    if let Err(e) = spawned {
        warn!("UI Automation not preloaded: no thread ({e})");
    }
}

/// Loads `name` from System32 and keeps it loaded for the rest of the process.
fn load_system_dll(name: PCWSTR) -> windows::core::Result<HMODULE> {
    // SAFETY: `name` is a NUL-terminated string; no file handle. The module is never freed.
    unsafe { LoadLibraryExW(name, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
}

/// Seconds since 1970; 0 with the clock set before it.
fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where this copy keeps its files.
struct Folders {
    settings_file: PathBuf,
    data_dir: PathBuf,
    /// The single-instance name.
    instance: String,
    /// The settings folder and the data folder of the copy named snip, each with Facet's
    /// folder it moves to (old, new). Empty with `SNIP_DATA_DIR` set: a test folder is
    /// never moved.
    legacy: Vec<(PathBuf, PathBuf)>,
}

impl Folders {
    /// The folders: `SNIP_DATA_DIR` for all three files, else `%APPDATA%\Facet` and
    /// `%LOCALAPPDATA%\Facet`. `None` when the variables are not set. Looks at no file.
    fn find() -> Option<Folders> {
        if let Some(dir) = snip_win::test_var_os!(snip_core::DATA_DIR_VAR).filter(|d| !d.is_empty())
        {
            let dir = PathBuf::from(dir);
            return Some(Folders {
                settings_file: dir.join("settings.toml"),
                instance: data_dir_instance(&dir),
                data_dir: dir,
                legacy: Vec::new(),
            });
        }
        let appdata = PathBuf::from(std::env::var_os("APPDATA")?);
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        let settings_file = snip_settings::settings_file(&appdata);
        let data_dir = snip_settings::data_dir(&local);
        let settings_dir = settings_file.parent()?.to_path_buf();
        Some(Folders {
            legacy: vec![
                (snip_settings::legacy_settings_dir(&appdata), settings_dir),
                (snip_settings::legacy_data_dir(&local), data_dir.clone()),
            ],
            settings_file,
            data_dir,
            instance: legacy::CORE_INSTANCE.to_owned(),
        })
    }

    /// Moves the copy named snip's folders to Facet's ([`legacy::migrate_folder`]); where
    /// one cannot move this run, the old folder is used. Only while holding the instance.
    /// Returns each old folder with what happened to it.
    fn settle(&mut self) -> Vec<(PathBuf, FolderMove)> {
        let mut moves = Vec::new();
        for (old, new) in &self.legacy {
            let outcome = legacy::migrate_folder(old, new);
            if let FolderMove::UseOld(_) = outcome {
                if self.data_dir == *new {
                    self.data_dir.clone_from(old);
                } else if let Some(name) = self.settings_file.file_name() {
                    self.settings_file = old.join(name);
                }
            }
            moves.push((old.clone(), outcome));
        }
        moves
    }

    /// The folders whose journal `uninstall-cleanup` puts back: Facet's data folder, then
    /// the copy named snip's (never another program's of that name).
    fn journal_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.data_dir.clone()];
        dirs.extend(
            self.legacy
                .iter()
                .filter(|(old, new)| *new == self.data_dir && legacy::holds_journal(old))
                .map(|(old, _)| old.clone()),
        );
        dirs
    }
}

/// Logs what [`Folders::settle`] did, once the log is open.
fn log_moves(moves: &[(PathBuf, FolderMove)]) {
    for (_, outcome) in moves {
        match outcome {
            FolderMove::Nothing => {}
            FolderMove::Moved => info!("moved to Facet's folder"),
            FolderMove::UseOld(_) => {
                warn!("cannot move it to Facet's folder; used this run, tried again next start")
            }
            FolderMove::Conflict => error!(
                "both this folder and Facet's exist: nothing merged, Facet's is used; \
                 the old one is left for a person to look at"
            ),
        }
    }
}

/// Prints where the "Always use this tool for Win+Shift+S" switch stands to the terminal
/// that ran this launch.
fn print_switch() {
    let status = screenclip::status(system_store().as_ref());
    print_to_console(&format!("Always use Facet for Win + Shift + S: {status}\n"));
}

/// `--crash-test` exercises the crash path or blocks the window thread. Restarts
/// inherit `SNIP_CRASH_TEST` but never the command line. Only for `tests\crash.rs`.
#[cfg(feature = "crash-test")]
mod crash_test {
    use std::time::{Duration, Instant};

    use windows::Win32::System::Diagnostics::Debug::RaiseException;
    use windows::Win32::UI::WindowsAndMessaging::{
        MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_QS_SENDMESSAGE, PeekMessageW,
        QS_SENDMESSAGE,
    };

    const ARG: &str = "--crash-test";
    const VAR: &str = "SNIP_CRASH_TEST";
    const AFTER: Duration = Duration::from_secs(1);
    /// The exception raised: a customer code with "SNP" in its low bytes.
    const EXCEPTION_CODE: u32 = 0xE053_4E50;
    /// `EXCEPTION_NONCONTINUABLE`.
    const NONCONTINUABLE: u32 = 1;

    #[derive(Debug, Clone, Copy)]
    pub enum Kind {
        Panic,
        Exception,
        Hang,
        Slow,
        Modal,
    }

    /// Takes `--crash-test <kind>` off the front of `args`, or else reads
    /// `SNIP_CRASH_TEST`.
    pub fn take(args: &mut Vec<String>) -> Result<Option<Kind>, String> {
        if args.first().is_some_and(|a| a == ARG) {
            let kind = args
                .get(1)
                .and_then(|k| parse(k))
                .ok_or_else(|| format!("{ARG} takes panic, exception, hang, slow or modal"))?;
            args.drain(..2);
            return Ok(Some(kind));
        }
        Ok(std::env::var(VAR).ok().as_deref().and_then(parse))
    }

    fn parse(word: &str) -> Option<Kind> {
        match word {
            "panic" => Some(Kind::Panic),
            "exception" => Some(Kind::Exception),
            "hang" => Some(Kind::Hang),
            "slow" => Some(Kind::Slow),
            "modal" => Some(Kind::Modal),
            _ => None,
        }
    }

    /// Ask the real message loop from another thread, just as a pipe client does.
    pub fn arm(kind: Kind, app: snip_core::AppHandle) {
        let _ = std::thread::Builder::new()
            .name("snip-crash-test".into())
            .spawn(move || {
                std::thread::sleep(AFTER);
                exercise(kind, app);
            });
    }

    #[allow(clippy::panic, reason = "the crash test's purpose")]
    fn exercise(kind: Kind, app: snip_core::AppHandle) {
        match kind {
            Kind::Panic => panic!("crash test"),
            // SAFETY: raises an exception that nothing handles; the crash handler ends the
            // process before anything unwinds.
            Kind::Exception => unsafe { RaiseException(EXCEPTION_CODE, NONCONTINUABLE, None) },
            Kind::Hang => {
                let _ = app.call::<()>(|_| {
                    loop {
                        std::thread::park();
                    }
                });
            }
            Kind::Slow => {
                // More than the hang limit in total, but a reply after every job.
                for _ in 0..4 {
                    if app
                        .call(|_| std::thread::sleep(Duration::from_secs(4)))
                        .is_none()
                    {
                        return;
                    }
                }
                let _ = app.call(|app| app.on_command(super::Command::Quit));
            }
            Kind::Modal => {
                let _ = app.call(|app| {
                    // Like a native dialog, answer sent messages for longer than the hang
                    // limit without returning to Core's outer loop. Never show a window.
                    let start = Instant::now();
                    let mut msg = MSG::default();
                    while let Some(left) = Duration::from_secs(18).checked_sub(start.elapsed()) {
                        let ms = left.as_millis().max(1) as u32;
                        // SAFETY: this thread's queue, no handles, a live output buffer.
                        unsafe {
                            let _ = MsgWaitForMultipleObjectsEx(
                                None,
                                ms,
                                QS_SENDMESSAGE,
                                MWMO_INPUTAVAILABLE,
                            );
                            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_QS_SENDMESSAGE);
                        }
                    }
                    app.on_command(super::Command::Quit);
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    use super::*;

    #[test]
    fn windows_review_oversize_unicode_file_has_a_path_error() {
        let path = format!(
            r"D:\{}pic.png",
            format!("{}\\", "像".repeat(100)).repeat(230)
        );
        assert!(path.encode_utf16().count() < 32767);
        let frame = snip_ipc::encode_request(&Request::Shell {
            args: ["--open-with".into(), path],
        });
        let error = snip_ipc::read_frame(&mut frame.as_slice()).unwrap_err();
        assert_eq!(error, IpcError::TooLarge);
        assert!(shell_send_error(error).contains("shorter"));
        assert!(shell_send_error(IpcError::Timeout).contains("busy"));
    }

    #[test]
    fn ordinary_start_and_capture_never_prepare_the_shell() {
        let calls = std::cell::Cell::new(0);
        let prepare = |words: &[&str]| {
            let args = words.iter().map(|s| (*s).into()).collect::<Vec<_>>();
            prepare_launch(parse_command(&args).unwrap(), |_| {
                calls.set(calls.get() + 1);
                Ok(())
            })
        };
        for words in [
            &[][..],
            &["capture"],
            &["record"],
            &["capture", "window"],
            &["settings"],
        ] {
            assert!(prepare(words).is_ok());
        }
        assert_eq!(calls.get(), 0);
        assert_eq!(
            prepare(&["--task", "settings"]),
            Ok(Command::Window(UiWindow::Settings))
        );
        assert_eq!(calls.get(), 1);
        assert!(matches!(
            prepare(&["--task", "screenshot"]),
            Ok(Command::Shell(_))
        ));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn install_relaunch_is_local_and_bound_to_the_running_version() {
        let own = UiWindow::Updated.word();
        for (args, restarted, show) in [
            (vec![own], false, true),
            (vec![own], true, false),
            (vec!["--after-update=0.0.0"], false, false),
            (vec!["--after-update="], false, false),
            (vec![], false, false),
        ] {
            let mut args: Vec<_> = args.into_iter().map(str::to_owned).collect();
            assert_eq!(take_update(&mut args, restarted), show);
            assert!(args.is_empty());
            assert_eq!(parse_command(&args), Ok(Command::Start));
            assert!(!take_update(&mut args, false));
        }
        let mut other = vec!["home".to_owned()];
        assert!(!take_update(&mut other, false));
        assert_eq!(parse_command(&other), Ok(Command::Window(UiWindow::Home)));
    }

    #[test]
    fn a_second_launch_checks_early_and_honours_the_pipe_deadline() {
        let ms = Duration::from_millis;
        let mut elapsed = Duration::ZERO;
        let mut probes = vec![elapsed];
        loop {
            let delay = pipe_poll(elapsed);
            if delay.is_zero() {
                break;
            }
            elapsed += delay;
            probes.push(elapsed);
            assert!(elapsed <= ms(5000));
        }
        assert_eq!(
            &probes[..=10],
            &(0..=10).map(|i| ms(i * 20)).collect::<Vec<_>>()
        );
        assert_eq!(
            &probes[11..],
            &(3..=50).map(|i| ms(i * 100)).collect::<Vec<_>>()
        );
        // Time already spent trying the pipe or claiming the instance counts.
        assert_eq!(pipe_poll(ms(199)), ms(1));
        assert_eq!(pipe_poll(ms(4997)), ms(3));
        assert_eq!(pipe_poll(ms(5030)), Duration::ZERO);
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::panic)]
    fn a_losing_cold_open_waits_for_the_pipe_reply_and_never_forwards_the_path() {
        let instance = format!("open-race-{}", std::process::id());
        let args = ["open".to_owned(), "probe.png".to_owned()];
        let command = Command::Open(PathBuf::from(r"D:\fixtures\probe.png"));
        let Launch::First(winner) = single_instance(&instance, &[]).unwrap() else {
            panic!("test instance already taken");
        };
        let (tx, rx) = std::sync::mpsc::channel();
        winner.on_args(move |args| tx.send(args).unwrap());
        for reply in [ExitCode::FAILURE, ExitCode::SUCCESS] {
            let mut attempts = 0;
            let result = launch(&instance, &args, &command, false, |request, _| {
                assert_eq!(
                    request,
                    &Request::OpenPicture {
                        path: r"D:\fixtures\probe.png".into()
                    }
                );
                attempts += 1;
                (attempts == 2).then_some(reply)
            });
            assert_eq!(result.err(), Some(reply));
            assert_eq!(attempts, 2);
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_chain_of_slow_restarts_stops_after_three() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("core-slow-{}.txt", std::process::id()));
        for (gap, ready_for) in [(121, Some(121)), (299, Some(299)), (600, None)] {
            std::fs::File::create_new(&file).unwrap();
            let allowed = (0..100)
                .take_while(|&i| {
                    allow_restart(
                        &mut RestartGuard::open(&file),
                        i * gap,
                        i != 0,
                        ready_for.map(Duration::from_secs),
                    )
                })
                .count();
            assert_eq!(allowed, 3);
            assert!(allow_restart(
                &mut RestartGuard::open(&file),
                3 * gap + 300,
                true,
                Some(Duration::from_secs(300))
            ));
            std::fs::remove_file(&file).unwrap();
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_minute_between_failures_does_not_bypass_the_restart_limit() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("core-restarts-{}.txt", std::process::id()));
        std::fs::File::create_new(&file).unwrap();
        let attempts = [0, 61, 122, 183].map(|now| {
            allow_restart(
                &mut RestartGuard::open(&file),
                now,
                now != 0,
                Some(Duration::from_secs(61)),
            )
        });
        std::fs::remove_file(file).unwrap();
        assert_eq!(attempts, [true, true, true, false]);
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::panic)]
    fn uninstall_asks_idle_core_even_when_silent_and_respects_cancel() {
        let instance = format!("uninstall-core-{}", std::process::id());
        let ui = format!("uninstall-unused-ui-{}", std::process::id());
        let video = format!("uninstall-unused-video-{}", std::process::id());
        let Launch::First(core) = single_instance(&instance, &[]).unwrap() else {
            panic!("test instance already taken");
        };
        let mut asked = 0;
        for silent in [true, false] {
            assert_eq!(
                prepare_removal(
                    &instance,
                    &ui,
                    &video,
                    silent,
                    QUIT_WAIT,
                    || false,
                    |_| {
                        asked += 1;
                        false
                    }
                ),
                Err(STILL_RUNNING)
            );
            assert!(!wait_for_instance_free(&instance, Duration::ZERO));
        }
        assert_eq!(asked, 2);
        assert_eq!(
            prepare_removal(
                &instance,
                &ui,
                &video,
                true,
                QUIT_WAIT,
                || false,
                |name| {
                    drop(core);
                    wait_for_instance_free(name, Duration::ZERO)
                }
            ),
            Ok(())
        );
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::panic)]
    fn uninstall_leaves_core_alone_when_a_clip_is_open() {
        let instance = format!("uninstall-clip-core-{}", std::process::id());
        let ui = format!("uninstall-clip-ui-{}", std::process::id());
        let video = format!("uninstall-clip-{}", std::process::id());
        let Launch::First(_core) = single_instance(&instance, &[]).unwrap() else {
            panic!("test instance already taken");
        };
        let Launch::First(_helper) = single_instance(&video, &[]).unwrap() else {
            panic!("test video helper already running");
        };
        for silent in [true, false] {
            let result = prepare_removal(
                &instance,
                &ui,
                &video,
                silent,
                QUIT_WAIT,
                || true,
                |_| panic!("unexpected Quit"),
            );
            assert_eq!(result, Err(11));
        }
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::panic)]
    fn uninstall_asks_core_before_waiting_for_a_finishing_video_helper() {
        let instance = format!("uninstall-video-core-{}", std::process::id());
        let ui = format!("uninstall-video-ui-{}", std::process::id());
        let video = format!("uninstall-video-{}", std::process::id());
        let Launch::First(core) = single_instance(&instance, &[]).unwrap() else {
            panic!("test instance already taken");
        };
        let Launch::First(helper) = single_instance(&video, &[]).unwrap() else {
            panic!("test video helper already running");
        };
        std::thread::scope(|scope| {
            let result = prepare_removal(
                &instance,
                &ui,
                &video,
                true,
                QUIT_WAIT,
                || false,
                |_| {
                    drop(core);
                    scope.spawn(move || {
                        std::thread::sleep(Duration::from_millis(80));
                        drop(helper);
                    });
                    true
                },
            );
            assert_eq!(result, Ok(()));
        });
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::panic)]
    fn uninstall_asks_the_helper_and_preserves_one_that_ignores_it() {
        let instance = format!("uninstall-unused-core-{}", std::process::id());
        let ui = format!("uninstall-ui-{}", std::process::id());
        let video = format!("uninstall-absent-video-{}", std::process::id());
        let Launch::First(settings) = single_instance(&ui, &[]).unwrap() else {
            panic!("test helper already running");
        };
        let (tx, rx) = std::sync::mpsc::channel();
        settings.on_args(move |args| {
            let _ = tx.send(args);
        });
        let unexpected = |_: &str| -> bool { panic!("unexpected Quit") };
        // This helper acknowledges synchronously and never exits. We can
        // check both the refusal and the live instance without a grace period.
        let try_remove = || {
            prepare_removal(
                &instance,
                &ui,
                &video,
                true,
                Duration::ZERO,
                || false,
                unexpected,
            )
        };
        assert_eq!(try_remove(), Err(SETTINGS_OPEN));
        assert_eq!(rx.try_recv().unwrap(), ["uninstall"]);
        assert!(!wait_for_instance_free(&ui, Duration::ZERO));
        drop(settings);
        assert_eq!(try_remove(), Ok(()));
    }

    /// The preload's call loads UI Automation's DLL, and it stays loaded.
    #[test]
    fn the_uia_dll_preloads_from_system32() {
        let module = load_system_dll(UIA_DLL).unwrap();
        // SAFETY: a NUL-terminated name; the handle is only compared.
        assert_eq!(unsafe { GetModuleHandleW(UIA_DLL) }.unwrap(), module);
    }
}
