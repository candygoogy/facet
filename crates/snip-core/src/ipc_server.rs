//! Core's end of the named pipe: requests from snip-ui and from later
//! `facet.exe` launches, run on Core's UI thread, where the [`App`] lives.
//!
//! A request is untrusted input. Each maps onto the App call a command line or a key makes
//! already; no request names a program, a file or a folder, so none can start, delete or
//! write one.

use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use snip_ipc::{Always, IpcError, Reply, Request, Server, session_pipe_name};
use snip_win::WinError;
use snip_win::screenclip::AlwaysStatus;
use tracing::{error, info};
use windows::Win32::Foundation::E_FAIL;

use crate::app::{App, AppHandle, SETTINGS_GEN_RETRIES};
use crate::command::{Command, Switch, name_from_mode};

/// How often [`keep_ipc`] tries again to listen.
const LISTEN_RETRY: Duration = Duration::from_secs(3);
/// After this many failed tries in a row the user is told once ([`NO_PIPE`]); the tries go on.
const TRIES_BEFORE_TELLING: u32 = 5;
/// What the user is told when Core still cannot listen: its windows and its helper cannot
/// reach it until then.
pub(crate) const NO_PIPE: &str = "Facet’s windows cannot reach it. Restart Facet";

/// The pipe of this session's Core ([`session_pipe_name`]), for the data folder that
/// `SNIP_DATA_DIR` names, if any: a test copy's pipe is its own, and a test's `snip quit`
/// never reaches the user's Core.
pub fn core_pipe_name() -> Result<String, WinError> {
    let dir = snip_win::test_var_os!(crate::app::DATA_DIR_VAR).filter(|d| !d.is_empty());
    session_pipe_name(dir.as_deref().map(Path::new))
        .map_err(|e| win_error("pipe: find this session's user", e))
}

fn win_error(context: &'static str, e: IpcError) -> WinError {
    match e {
        IpcError::Windows(code) => WinError::new(context, code),
        _ => WinError::new(context, E_FAIL.0),
    }
}

/// Listens on [`core_pipe_name`] and answers each request on `app`'s thread.
pub fn start_ipc(app: Arc<AppHandle>) -> Result<Server, WinError> {
    let name = core_pipe_name()?;
    let server =
        Server::listen_with_client::<snip_ipc::CoreProtocol>(&name, move |request, client| {
            // A panic here is caught, not a crash: the connection closes without a reply.
            snip_win::catch_panic(AssertUnwindSafe(|| answer_client(&app, request, client)))
                .unwrap_or_else(|_| {
                    error!("pipe: answering a request failed");
                    Reply::Refused {
                        reason: "Facet could not do that".to_owned(),
                    }
                })
        })
        .map_err(|e| win_error("pipe: listen", e))?;
    info!("pipe: listening");
    Ok(server)
}

/// Core's pipe server for as long as it is kept: [`start_ipc`] now, and while that fails
/// (the name still held by a Core that crashed and is ending, or taken by another
/// program), again every [`LISTEN_RETRY`] on a thread of its own. The failure is logged
/// once, the success that follows once. Dropping it stops the server and the retries.
pub struct KeptIpc {
    state: Arc<(Mutex<Kept>, Condvar)>,
    retry: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Kept {
    server: Option<Server>,
    ended: bool,
}

/// Starts Core's pipe server, and keeps trying while it cannot listen ([`KeptIpc`]).
pub fn keep_ipc(app: Arc<AppHandle>) -> KeptIpc {
    let state = Arc::new((Mutex::new(Kept::default()), Condvar::new()));
    let e = match start_ipc(Arc::clone(&app)) {
        Ok(server) => {
            lock(&state.0).server = Some(server);
            return KeptIpc { state, retry: None };
        }
        Err(e) => e,
    };
    // Meanwhile later launches hand over their command line, as before the pipe.
    error!("pipe: cannot listen: {e}; trying again every few seconds");
    let thread_state = Arc::clone(&state);
    let retry = std::thread::Builder::new()
        .name("snip-pipe-retry".into())
        .spawn(move || retry_listen(&thread_state, &app));
    if retry.is_err() {
        error!("pipe: cannot start the thread that tries again; no pipe until Core restarts");
    }
    KeptIpc {
        state,
        retry: retry.ok(),
    }
}

fn lock(m: &Mutex<Kept>) -> std::sync::MutexGuard<'_, Kept> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn retry_listen(state: &(Mutex<Kept>, Condvar), app: &Arc<AppHandle>) {
    let (kept, wake) = state;
    let mut failed = 0u32;
    loop {
        let guard = lock(kept);
        let (guard, _) = wake
            .wait_timeout_while(guard, LISTEN_RETRY, |k| !k.ended)
            .unwrap_or_else(PoisonError::into_inner);
        if guard.ended {
            return;
        }
        drop(guard);
        if let Ok(server) = start_ipc(Arc::clone(app)) {
            let mut guard = lock(kept);
            if guard.ended {
                drop(guard);
                drop(server);
            } else {
                guard.server = Some(server);
            }
            return;
        }
        failed += 1;
        if failed == TRIES_BEFORE_TELLING {
            error!("pipe: still cannot listen; the user is told");
            let _ = app.call(App::tell_no_pipe);
        }
    }
}

impl Drop for KeptIpc {
    fn drop(&mut self) {
        let server = {
            let mut guard = lock(&self.state.0);
            guard.ended = true;
            guard.server.take()
        };
        self.state.1.notify_all();
        if let Some(retry) = self.retry.take() {
            let _ = retry.join();
        }
        // A server the retry made after the lock above was dropped there.
        drop(server);
    }
}

/// The request a command line makes over the pipe; `None` for the commands that keep the
/// command-line forwarding (`--uri` links), print by themselves (`screenclip status`) or
/// only start Core.
pub fn request_for(command: &Command) -> Option<Request> {
    Some(match command {
        Command::Capture { mode, delay } => Request::Capture {
            mode: mode.map(name_from_mode),
            delay_seconds: delay.unwrap_or(0),
        },
        Command::Record { mode } => Request::Record { mode: *mode },
        Command::Shell(action) => Request::Shell {
            args: action.arguments(),
        },
        Command::Open(path) => Request::OpenPicture {
            path: path.to_string_lossy().into_owned(),
        },
        Command::Pause => Request::Pause,
        Command::Resume => Request::Resume,
        Command::Quit => Request::Quit,
        Command::Screenclip(Switch::On) => Request::Screenclip { on: true },
        Command::Screenclip(Switch::Off) => Request::Screenclip { on: false },
        Command::Start
        | Command::Link(_)
        | Command::Screenclip(Switch::Status)
        | Command::Window(_)
        | Command::UninstallCleanup => return None,
    })
}

/// The reason given when Core's UI thread did not get to a request in time, or Core ended.
const CLOSING: &str = "Facet is busy or closing";

/// Runs `request` on the App behind `app` and gives its reply. Called on a pipe
/// connection's thread; it waits for the UI thread.
pub fn answer(app: &AppHandle, request: Request) -> Reply {
    answer_client(app, request, &|| None)
}

pub(crate) fn answer_client(
    app: &AppHandle,
    request: Request,
    client: &dyn Fn() -> Option<snip_ipc::Client>,
) -> Reply {
    let ok = |done: Option<()>| match done {
        Some(()) => Reply::Ok,
        None => refused(CLOSING),
    };
    match request {
        Request::Capture {
            mode,
            delay_seconds,
        } => ok(app.call(move |a| {
            a.request_screenshot(mode, (delay_seconds > 0).then_some(delay_seconds));
        })),
        Request::TextExtractor => match app.call(App::open_text_extractor) {
            Some(true) => Reply::Ok,
            Some(false) => refused("Text recognition is off in the settings"),
            None => refused(CLOSING),
        },
        Request::PinClipboard => match app.call(App::pin_clipboard) {
            Some(true) => Reply::Ok,
            Some(false) => refused("Pin to screen is off in the settings"),
            None => refused(CLOSING),
        },
        Request::Shell { args } => {
            let action = match crate::shell_launch::Action::parse(&args) {
                Ok(action) => action,
                Err(reason) => return refused(reason),
            };
            match app.call(move |a| action.run(a, App::external_clip)) {
                Some(Ok(())) => Reply::Ok,
                Some(Err(reason)) => refused(reason),
                None => refused(CLOSING),
            }
        }
        Request::OpenPicture { path } => {
            crate::open_picture::serve_open_picture(app, Path::new(&path), client())
        }
        Request::OpenClipboard { sequence } => {
            crate::open_picture::serve_open_clipboard(app, sequence, client())
        }
        // The overlay on its Record side; Freeform becomes Rectangle there.
        Request::Record { mode } => match app.call(move |a| a.record_request(mode)) {
            Some(Ok(())) => Reply::Ok,
            Some(Err(reason)) => refused(reason),
            None => refused(CLOSING),
        },
        // From `facet-video.exe`, on every change of the recording.
        Request::RecordingState { state } => ok(app.call(move |a| a.on_recording_state(state))),
        Request::Pause => ok(app.call(|a| a.on_command(Command::Pause))),
        Request::Resume => ok(app.call(|a| a.on_command(Command::Resume))),
        // Answered first; Core then ends as `snip quit` ends it: each editor with unsaved
        // edits asks, the keys go back to Windows, Windows settings stay as they are.
        Request::Quit => {
            app.post(|a| a.on_command(Command::Quit));
            Reply::Ok
        }
        Request::PrepareUpdate { quit, sent } => {
            let Some(wait) = snip_ipc::update::remaining(sent) else {
                return refused(CLOSING);
            };
            let peer = client();
            app.call_within(
                move |a| {
                    let recording = a.video_blocks_update();
                    let unsaved = a.has_unsaved_picture();
                    if !recording && unsaved && !a.request_update_recovery() {
                        return refused(CLOSING);
                    }
                    let reply = update_permission(recording, unsaved);
                    if quit && reply == Reply::Ok {
                        if !peer.is_some_and(|p| p.connected())
                            || snip_ipc::update::remaining(sent).is_none()
                        {
                            return refused(CLOSING);
                        }
                        a.finish_quit(true);
                    }
                    reply
                },
                wait,
            )
            // Asked without quitting while a dialog such as Save As holds the window's
            // thread: the picture still waits. Once Core has gone, the next question finds
            // no one.
            .unwrap_or_else(|| {
                refused(if quit {
                    CLOSING
                } else {
                    snip_ipc::update::UNSAVED
                })
            })
        }
        // Answered once the file's settings are applied, so the `Status` asked next reads
        // them: a read that a write of Core's overtook is read again.
        Request::SettingsChanged => {
            for _ in 0..SETTINGS_GEN_RETRIES {
                let Some(look) = app.reload_settings_off_thread() else {
                    return refused(CLOSING);
                };
                match app.call(move |a| a.apply_current_settings(look)) {
                    Some(true) => return Reply::Ok,
                    Some(false) => {}
                    None => return refused(CLOSING),
                }
            }
            match app.reload_settings_off_thread() {
                Some(look) => ok(app.call(move |a| a.apply_reloaded_settings(look))),
                None => refused(CLOSING),
            }
        }
        Request::Screenclip { on } => app
            .call(move |a| {
                let switch = if on { Switch::On } else { Switch::Off };
                a.on_command(Command::Screenclip(switch));
                status(a)
            })
            .unwrap_or_else(|| refused(CLOSING)),
        Request::FirstNotification => match app.call(App::send_first_notification) {
            Some(true) => Reply::Ok,
            Some(false) => refused("Windows notifications are unavailable"),
            None => refused(CLOSING),
        },
        Request::OpenWithStatus { retry } => app
            .call(move |a| Reply::OpenWith {
                state: a.open_with.status(retry),
            })
            .unwrap_or_else(|| refused(CLOSING)),
        Request::SettingsStatus(audio) => {
            // Off takes effect in its turn, before any recording asked for later, also when
            // Core is in a dialog and nobody waits for this answer any more.
            let off = audio.turned_off();
            if off != Default::default() {
                app.post(move |a| a.remember_record_sound(off));
            }
            let Some(look) = app.reload_settings_off_thread() else {
                return refused(CLOSING);
            };
            app.call(move |a| {
                a.apply_reloaded_settings(look);
                // Settings may have shown the switch as off again by now.
                if audio.turned_on_too_long_ago() {
                    return refused(CLOSING);
                }
                a.remember_record_sound(audio);
                settings_status(a)
            })
            .unwrap_or_else(|| refused(CLOSING))
        }
        Request::Status => app
            .call(|a| {
                a.retry_failed_keys();
                status(a)
            })
            .unwrap_or_else(|| refused(CLOSING)),
    }
}

fn update_permission(recording: bool, unsaved: bool) -> Reply {
    match (recording, unsaved) {
        (true, _) => refused(snip_ipc::update::RECORDING),
        (_, true) => refused(snip_ipc::update::UNSAVED),
        _ => Reply::Ok,
    }
}

fn refused(reason: &str) -> Reply {
    Reply::Refused {
        reason: reason.to_owned(),
    }
}

pub(crate) fn settings_status(app: &App) -> Reply {
    let mut reply = status(app);
    if let Reply::Status { audio, .. } = &mut reply {
        *audio = app.recording_audio();
    }
    reply
}

pub(crate) fn status(app: &App) -> Reply {
    Reply::Status {
        audio: None,
        paused: app.is_paused(),
        recording: app.recording(),
        hook_alive: app.hook_alive(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        always: match app.always_status() {
            AlwaysStatus::Off => Always::Off,
            AlwaysStatus::Active => Always::On,
            AlwaysStatus::NeedsUserStep(step) => Always::NeedsUserStep {
                step: step.to_owned(),
            },
            AlwaysStatus::Failed(why) => Always::Failed { why },
        },
        failed_shortcuts: app
            .last_applied()
            .failed_shortcuts
            .iter()
            .map(ToString::to_string)
            .collect(),
        first_run_done: app.first_run_done(),
    }
}

#[cfg(test)]
mod tests {
    use snip_geometry::Mode;

    use super::*;

    #[test]
    fn update_waits_for_both_a_recording_and_unsaved_edits() {
        for unsaved in [true, false] {
            assert_eq!(update_permission(true, unsaved), refused("recording"));
        }
        assert_eq!(update_permission(false, true), refused("unsaved"));
        assert_eq!(update_permission(false, false), Reply::Ok);
    }

    #[test]
    fn explorer_requests_use_only_the_checked_pipe_and_round_trip_without_path_loss() {
        use crate::shell_launch::Action;
        use crate::{parse_command, window_may_carry};
        for args in [
            [
                "--open-with".into(),
                format!(r"D:\{}Foto è 画像.png", "one folder\\".repeat(55)),
            ],
            [
                "--open-with".into(),
                r"\\Server\Shared folder\Fête.MP4".into(),
            ],
            ["--task".into(), "screenshot".into()],
            ["--task".into(), "recording".into()],
            ["--task".into(), "colour".into()],
            ["--task".into(), "settings".into()],
        ] {
            let cmd = parse_command(&args).unwrap();
            assert!(!window_may_carry(&cmd));
            let request = request_for(&cmd).unwrap();
            let wire = snip_ipc::encode_request(&request);
            let body = snip_ipc::read_frame(&mut wire.as_slice()).unwrap();
            let Request::Shell { args: received } = snip_ipc::decode_request(&body).unwrap() else {
                panic!("unexpected command");
            };
            assert_eq!(received, args);
            assert_eq!(cmd, Command::Shell(Action::parse(&received).unwrap()));
        }
        assert!(parse_command(&["--register-shell".into()]).is_err());
    }

    #[test]
    fn a_command_line_and_its_request_mean_the_same() {
        let capture = Command::Capture {
            mode: Some(Mode::Window),
            delay: Some(5),
        };
        assert_eq!(
            request_for(&capture),
            Some(Request::Capture {
                mode: Some(snip_settings::ModeName::Window),
                delay_seconds: 5
            })
        );
        assert_eq!(
            request_for(&Command::Capture {
                mode: None,
                delay: None
            }),
            Some(Request::Capture {
                mode: None,
                delay_seconds: 0
            })
        );
        assert_eq!(
            request_for(&Command::Screenclip(Switch::Off)),
            Some(Request::Screenclip { on: false })
        );
        assert_eq!(request_for(&Command::Screenclip(Switch::Status)), None);
        assert_eq!(request_for(&Command::Start), None);
        assert_eq!(
            request_for(&Command::Record {
                mode: Some(snip_settings::ModeName::FullScreen)
            }),
            Some(Request::Record {
                mode: Some(snip_settings::ModeName::FullScreen)
            })
        );
        assert_eq!(
            request_for(&Command::Open(std::path::PathBuf::from(r"D:\a.png"))),
            Some(Request::OpenPicture {
                path: r"D:\a.png".to_owned()
            })
        );
    }
}
