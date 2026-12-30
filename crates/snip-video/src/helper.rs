//! `facet-video.exe`'s life: its pipe, the recording session, and the loop of its UI thread,
//! which owns the windows (countdown, border, record bar) and the recorder.
//!
//! Nothing slow runs on the UI thread: the recorder is prepared, stopped, discarded and
//! dropped on worker threads, which post their results back ([`Event`]). The pipe's
//! connection threads hand each request to the UI thread and wait for its answer; a
//! `Finish` is answered once the file is closed. State reports to Core go out on their own
//! thread ([`link::report`]), never waited for.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use snip_geometry::Rect;
use snip_geometry::video::{even_size, uses_hardware_encoder};
use snip_ipc::{
    JobError, RecState, RecordJob, Server, StopReason, Target, VideoProtocol, VideoReply,
    VideoRequest, clip_name_is_free, clip_path_allowed, validate, video_pipe_name,
};
use snip_media::{
    Armed, GraphicsDevice, MediaDevice, MediaError, Recorder, RecorderHooks, Summary,
    TICKS_PER_SECOND, TOO_SHORT, Ticks, media_device, warm_encoder, warm_encoder_for,
};
use snip_render::window::transient;
use snip_render::{Backend, GameHudOutcome, RecordBarState, Renderer};
use snip_settings::{GameHudMode, Settings};
use snip_win::{Launch as InstanceLaunch, single_instance};
use tracing::{error, info, info_span, warn};
use windows::Win32::Foundation::{FILETIME, HANDLE, LPARAM, WAIT_EVENT, WAIT_TIMEOUT, WPARAM};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, GetProcessTimes, INFINITE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetCursorPos, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, PostThreadMessageW, QS_ALLINPUT, TranslateMessage, WM_APP, WM_QUIT,
};

use crate::clip_window::ClipWindow;

use crate::border::Border;
use crate::control_bar::{BarAction, ControlBar, Look, MicSwitch, mic_state, rec_mic};
use crate::countdown::Countdown;
use crate::cue::{self, Cue};
use crate::follow::{self, Follow, Screen, Spot};
use crate::game_hud::GameHud;
use crate::link;
use crate::session::{ALREADY_RUNNING, Cmd, Session};

/// The command line.
pub const USAGE: &str =
    "usage: facet-video [--data <folder>] [--settings <file>] record | clip <path>";
/// The exit code after handing the arguments to the helper already running
/// ([`snip_ipc::HELPER_FORWARDED_EXIT`]).
const FORWARDED_EXIT: u8 = snip_ipc::HELPER_FORWARDED_EXIT;
/// How long a request waits for the UI thread's answer.
const REPLY_WAIT: Duration = Duration::from_millis(1500);
/// How long a `Finish` waits for the file to be closed.
const FINISH_WAIT: Duration = Duration::from_secs(10);
/// A helper started for a recording that gets no `Start` exits after this. Core starts it
/// ahead of the job, as the overlay shows its Record side, and tells it to end when the
/// overlay closes without a recording; this covers a user who stays long on the Record side
/// (the Start then starts a new helper) and a Core that ended without saying so. While it
/// waits it holds its graphics device and pipe only: no window, no capture, no audio device.
const IDLE_EXIT: Duration = Duration::from_secs(60);
/// The longest the helper waits, ready to end, for the clip windows' work that owns a
/// temporary file (a trim or GIF export, cancelled by its window's close, stops within a
/// frame; an opening clip's remux may still be running). Save as copies are not bounded by
/// it ([`crate::clip_window::saves_holding`]).
const TRIM_WAIT: Duration = Duration::from_secs(5);
/// After [`TRIM_WAIT`], what still runs is cut ([`crate::clip_window::cut_temp_work`]) and
/// given this long to remove its temporary.
const CUT_WAIT: Duration = Duration::from_secs(1);

/// What the helper does about ending, at a turn of its loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndStep {
    /// Not now.
    Stay,
    /// Waited long enough: cut the work still running, then wait a little for it.
    Cut,
    /// End now.
    Exit,
}

/// Whether the helper ends now: `ready` (its own reasons met) and no worker owning a
/// temporary file running (`work`). With one running it waits [`TRIM_WAIT`] from when it
/// was first ready (`since`, kept between calls; cleared while not ready), then cuts it and
/// waits [`CUT_WAIT`] more, then ends anyway.
fn end_step(ready: bool, work: usize, since: &mut Option<Instant>, now: Instant) -> EndStep {
    if !ready {
        *since = None;
        return EndStep::Stay;
    }
    if work == 0 {
        return EndStep::Exit;
    }
    let waited = now.saturating_duration_since(*since.get_or_insert(now));
    if waited >= TRIM_WAIT + CUT_WAIT {
        warn!(
            work,
            "a clip window's work did not end in time; the helper ends anyway"
        );
        EndStep::Exit
    } else if waited >= TRIM_WAIT {
        EndStep::Cut
    } else {
        EndStep::Stay
    }
}

/// What becomes of a prepare's result.
#[derive(Debug, PartialEq, Eq)]
enum Fate<T, E> {
    /// The recorder of the job counting down now.
    Arm(T),
    /// That job's prepare failed: the job ends with this error.
    Fail(E),
    /// Another job's, or no longer wanted: an armed recorder is thrown away off the UI
    /// thread, an error only logged.
    Dispose(Option<T>),
}

/// The fate of a prepare made for job `of` while job `current` is the session's: armed
/// only for that job, while it counts down and holds no recorder yet (`armed`).
fn fate<T, E>(r: Result<T, E>, of: u64, current: u64, counting: bool, armed: bool) -> Fate<T, E> {
    let wanted = of == current && counting;
    match r {
        Ok(t) if wanted && !armed => Fate::Arm(t),
        Err(e) if wanted => Fate::Fail(e),
        Ok(t) => Fate::Dispose(Some(t)),
        Err(_) => Fate::Dispose(None),
    }
}

/// A request is acted on only this long before its connection gives up waiting for the
/// answer, so the helper never does what Core was told it refused.
const REPLY_MARGIN: Duration = Duration::from_millis(100);
/// How long the last report may take to reach Core before the helper exits.
const LAST_REPORT_WAIT: Duration = Duration::from_secs(2);
/// The longest wait of the loop while something animates (the frame clock's fallback).
const FRAME_LIMIT_MS: u32 = 50;
/// One second of the countdown.
const SECOND: Duration = Duration::from_secs(1);
/// The longest wait of the loop, in milliseconds, while something may change without waking
/// it (a worker's count, a stalled Save as copy, the end's waits): it looks once a second.
const LOOK_MS: u32 = 1000;
/// A recording stopped within this much of [`TOO_SHORT`] may still be too short to keep: its
/// clip window shows only once the clip is there, so that it never shows only to go.
const STAND_IN_MARGIN: Ticks = TICKS_PER_SECOND / 10;

/// Formats the active recording shortcut (`extra_record` if configured, else `record`) as
/// individual keycap labels for the game HUD Start pill.
fn shortcut_caps_for(settings: &Settings) -> Vec<String> {
    let shortcut = settings
        .shortcuts
        .extra_record
        .unwrap_or(settings.shortcuts.record);
    shortcut
        .to_string()
        .split('+')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether the post-Stop clip review window must be suppressed (neither pre-opened at Stop
/// nor opened at Finished): always for quiet game recordings, or when a full-screen app is
/// currently in front (`is_full_screen`).
fn suppress_review(quiet_game: bool, is_full_screen: impl FnOnce() -> bool) -> bool {
    quiet_game || is_full_screen()
}

/// Whether a recording stopped at `elapsed` ticks is long enough to pre-open its clip
/// window (which takes the foreground) at Stop: anything below [`TOO_SHORT`] is likely to
/// end as `TooShort` and must not steal focus. Should a borderline clip still finish,
/// `open_review` opens it normally once the file is closed.
fn should_review_ahead(elapsed: Ticks) -> bool {
    elapsed >= TOO_SHORT
}

/// The loop's wait while nothing moves, in milliseconds: until `due` (from now), at least
/// 1 ms. While `quiet` (nothing can change without waking the loop) it waits for exactly
/// that, or for ever with nothing due; otherwise at most [`LOOK_MS`].
fn idle_wait_ms(due: Option<Duration>, quiet: bool) -> u32 {
    let longest = if quiet { INFINITE - 1 } else { LOOK_MS };
    match due {
        None if quiet => INFINITE,
        None => LOOK_MS,
        Some(d) => u32::try_from(d.as_millis())
            .unwrap_or(u32::MAX)
            .clamp(1, longest),
    }
}

/// How long the loop waits for its next turn, in milliseconds, its windows `animating` or
/// not: for the frame clock at most [`FRAME_LIMIT_MS`] while they do; otherwise
/// [`idle_wait_ms`] with `idle` (when the next thing is due, from now, and whether the
/// loop is quiet), asked only then.
pub(crate) fn loop_wait_ms(
    animating: bool,
    idle: impl FnOnce() -> (Option<Duration>, bool),
) -> u32 {
    if animating {
        return FRAME_LIMIT_MS;
    }
    let (due, quiet) = idle();
    idle_wait_ms(due, quiet)
}

/// Whether the UI loop should paint a frame after `MsgWaitForMultipleObjectsEx` returned
/// `woke`, having waited on `handles_len` handles (`signalled` when one of them fired).
///
/// - When `animating` was true before the wait, a frame runs only on a `FrameClock` signal
///   (`woke` within `0..handles_len` matching `transient::is_frame`) or `WAIT_TIMEOUT`.
///   Win32 message wakeups (`WAIT_OBJECT_0 + handles_len`) drain messages and update state
///   without bypassing `FrameClock` and spinning above display refresh rate.
/// - When `animating` was false before the wait, a frame runs only if handling messages/events
///   just transitioned `needs_frame` to true (immediate first-show prime, hover, or timer).
pub(crate) fn should_run_frame(
    animating: bool,
    woke: WAIT_EVENT,
    handles_len: usize,
    signalled: Option<HANDLE>,
    now_needs_frame: bool,
) -> bool {
    if animating {
        woke == WAIT_TIMEOUT
            || (usize::try_from(woke.0)
                .ok()
                .is_some_and(|i| i < handles_len)
                && transient::is_frame(signalled))
    } else {
        now_needs_frame
    }
}

/// What the program was started for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    /// `record`: wait for one `Start` on the pipe.
    Record,
    /// `clip <path>`: open a clip in the player. Takes a `Start` too.
    Clip(PathBuf),
    /// A user-selected file opened read only.
    ExternalClip(PathBuf),
}

fn log_ready(launch: &Launch, main_started: Instant) {
    info!(
        ready_ms = main_started.elapsed().as_millis() as u64,
        process_ms = process_age_ms(),
        launch = match launch {
            Launch::Clip(_) | Launch::ExternalClip(_) => "clip",
            Launch::Record => "record",
        },
        "facet-video ready"
    );
}

/// Reads the command line (without the program's name): the folders Core named
/// (`--data <folder>`, `--settings <file>`, each at most once, before the command), then the
/// command.
pub fn parse_command(args: &[String]) -> Result<(link::Folders, Launch), String> {
    let mut folders = link::Folders::default();
    let mut rest = args;
    loop {
        match rest {
            [flag, value, tail @ ..]
                if flag == snip_ipc::HELPER_DATA_ARG && folders.data.is_none() =>
            {
                folders.data = Some(PathBuf::from(value));
                rest = tail;
            }
            [flag, value, tail @ ..]
                if flag == snip_ipc::HELPER_SETTINGS_ARG && folders.settings.is_none() =>
            {
                folders.settings = Some(PathBuf::from(value));
                rest = tail;
            }
            _ => break,
        }
    }
    Ok((folders, parse_args(rest)?))
}

// Only the checked pipe can carry a file to a running helper.
fn instance_args<'a>(launch: &Launch, args: &'a [String]) -> &'a [String] {
    match launch {
        Launch::Record => args,
        Launch::Clip(_) | Launch::ExternalClip(_) => &[],
    }
}

/// Reads the command itself (`record`, `clip <path>`).
pub fn parse_args(args: &[String]) -> Result<Launch, String> {
    match args {
        [cmd] if cmd == "record" => Ok(Launch::Record),
        [cmd, path] if cmd == "external-clip" => Ok(Launch::ExternalClip(PathBuf::from(path))),
        [cmd, path] if cmd == "clip" => Ok(Launch::Clip(PathBuf::from(path))),
        _ => Err(format!("unknown arguments: {}", args.join(" "))),
    }
}

/// Wakes the UI thread's loop from another thread.
#[derive(Debug, Clone, Copy)]
struct Waker(u32);

impl Waker {
    fn wake(self) {
        // SAFETY: a thread message to our UI thread; plain values. Lost only if the thread
        // has ended, when nobody waits any more.
        let _ = unsafe { PostThreadMessageW(self.0, WM_APP, WPARAM(0), LPARAM(0)) };
    }
}

/// What other threads tell the UI thread.
enum Event {
    /// The file, if any, stays at its name through the UI queue.
    Request(Asked, Option<std::fs::File>),
    /// The recorder of job `.0` is prepared (or could not be).
    Prepared(u64, Result<Armed, MediaError>),
    /// The recording of job `.0` stopped by itself.
    StoppedByItself(u64, StopReason),
    /// `Recorder::stop` or `Recorder::stop_without_remux` of job `.0` is done.
    Stopped(u64, Result<Summary, MediaError>),
    /// A worker that gives nothing back ended (a discard).
    WorkerDone,
    /// The last decoder of a closed clip has gone.
    DecodersGone,
    /// Did the device give memory back, or did a new Start get there first?
    CleanupDone(bool),
    /// The session locked or was disconnected, the PC is going to sleep or the display
    /// turned off.
    Away(snip_win::Away),
}

/// Start cancels a queued trim. Only a trim already running can delay the
/// prepare worker, and the UI never waits on this lock.
#[derive(Default)]
struct ClipCleanup {
    cancelled: Mutex<bool>,
}

impl ClipCleanup {
    fn at_start(self: &Arc<Self>) -> Option<Arc<Self>> {
        if let Ok(mut cancelled) = self.cancelled.try_lock() {
            *cancelled = true;
            None
        } else {
            Some(Arc::clone(self))
        }
    }

    fn run(&self, trim: impl FnOnce()) -> bool {
        let cancelled = self
            .cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *cancelled {
            return false;
        }
        trim();
        true
    }
}

/// A request from Core, where its answer goes, and until when the asker waits for it.
pub struct Asked {
    /// The request.
    pub request: VideoRequest,
    /// Where the answer goes.
    pub reply: Sender<VideoReply>,
    /// After this the connection has answered "did not answer" already.
    pub deadline: Instant,
}

impl Asked {
    /// Take over the hold on the pipe thread. Core can leave while the
    /// request waits for the UI thread, before we can answer it.
    fn queued(self, data: impl FnOnce() -> Option<PathBuf>) -> Result<Event, VideoReply> {
        let held = if let VideoRequest::OpenClip { path } = &self.request
            && data().is_some_and(|d| snip_ipc::is_temporary_clip(path, &d))
        {
            Some(
                crate::clip_file::open_recording(path, true).map_err(|_| VideoReply::Refused {
                    reason: "The recording is unavailable".into(),
                })?,
            )
        } else {
            None
        };
        Ok(Event::Request(self, held))
    }

    /// A request sent at `sent` whose connection waits `wait` for the answer: it is acted
    /// on until [`REPLY_MARGIN`] before that.
    pub fn new(
        request: VideoRequest,
        reply: Sender<VideoReply>,
        sent: Instant,
        wait: Duration,
    ) -> Asked {
        Asked {
            request,
            reply,
            deadline: sent + wait.saturating_sub(REPLY_MARGIN),
        }
    }

    /// The request and its answer's way while it may still be acted on at `now`; `None`
    /// (logged, and the answer's way closed) once its asker has given up: a `Start` Core
    /// was told was refused must not start a recording later.
    pub fn live(self, now: Instant) -> Option<(VideoRequest, Sender<VideoReply>)> {
        if now > self.deadline {
            warn!("a request came too late to act on; dropped");
            return None;
        }
        Some((self.request, self.reply))
    }
}

/// The recorder's stage.
enum Rec {
    None,
    Armed(Armed),
    Running(Recorder),
}

/// A recorder keeps its clip on drop. If the worker cannot start, run
/// the requested action on the caller as the closure is dropped. Discard
/// must still delete the clip, and Stop must report how the recording ended.
fn end_worker(end: impl FnOnce(bool)) -> impl FnOnce() {
    struct End<F: FnOnce(bool)>(Option<F>);
    impl<F: FnOnce(bool)> End<F> {
        fn finish(&mut self, started: bool) {
            if let Some(end) = self.0.take() {
                end(started);
            }
        }
    }
    impl<F: FnOnce(bool)> Drop for End<F> {
        fn drop(&mut self) {
            self.finish(false);
        }
    }
    let mut pending = End(Some(end));
    move || pending.finish(true)
}

/// The zone and the screen it is on.
#[derive(Debug, Clone, Copy)]
struct Geo {
    zone: Rect,
    screen: Screen,
}

/// The process's age in milliseconds (from its creation, so the loader counts too).
fn process_age_ms() -> Option<u64> {
    let (mut created, mut exited, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: this process's pseudo-handle; four live out pointers.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }
    .ok()?;
    // SAFETY: plain call.
    let now = unsafe { GetSystemTimePreciseAsFileTime() };
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    Some(t(now).saturating_sub(t(created)) / 10_000)
}

/// Which stop reason a recorder error stands for.
pub fn reason_of(e: &MediaError) -> StopReason {
    match e {
        MediaError::TargetGone => StopReason::TargetClosed,
        MediaError::TooSmall => StopReason::TooSmall,
        MediaError::DisplayLost => StopReason::DisplayLost,
        MediaError::DiskFull => StopReason::DiskFull,
        MediaError::Disk(_) => StopReason::WriteFailed,
        MediaError::NoMediaFeatures => StopReason::NoMediaFeatures,
        _ => StopReason::EncoderFailed,
    }
}

/// Core may have restarted while this helper is still discarding an earlier
/// job. An empty file from the new Core is not safe for that worker to open
/// or remove. Keep the names until all outstanding prepares and ends finish.
fn take_clip_name(path: &Path, workers: usize, pending: &mut Vec<PathBuf>) -> bool {
    if workers == 0 {
        pending.clear();
    }
    if !clip_name_is_free(path)
        || pending
            .iter()
            .any(|old| snip_ipc::clip_names_may_match(old, path))
    {
        return false;
    }
    pending.push(path.to_path_buf());
    true
}

/// The words for Core when a job is refused.
fn job_refusal(e: JobError) -> &'static str {
    match e {
        JobError::ZoneTooSmall => "Select a bigger area",
        JobError::BadFps => "The frame rate must be 30 or 60",
        JobError::BadPath => "The recording's file is not in the recordings folder",
    }
}

/// True when `path` is a clip the helper may open: one of the recordings folder, or of the
/// temporary recordings folder that holds the clips made while auto-save is off.
fn clip_allowed(path: &std::path::Path) -> bool {
    link::data_dir().is_some_and(|data| snip_ipc::is_temporary_clip(path, &data))
        || snip_win::recordings_folder(&link::settings().recording.folder)
            .is_ok_and(|folder| clip_path_allowed(path, &folder))
}

/// Removes, on a thread of its own, the temporaries a helper (or Core) that was killed or
/// crashed left in the recordings folder: those of processes no longer running.
fn sweep_leftovers() {
    let spawned = std::thread::Builder::new()
        .name("facet-video-sweep".into())
        .spawn(|| {
            let setting = link::settings().recording.folder;
            let Ok(folder) = snip_win::recordings_path(&setting) else {
                return;
            };
            // Only a process known to have ended: one that cannot be opened may still
            // run (or be ending) and hold its temporary.
            let ended = |pid: u32| {
                pid != std::process::id() && snip_win::liveness(pid) == snip_win::Liveness::Ended
            };
            let removed = crate::clip_window::sweep_leftovers(&folder, &ended);
            if removed > 0 {
                info!(removed, "temporaries left by an ended process removed");
            }
        });
    if let Err(e) = spawned {
        warn!("no thread to sweep leftovers: {e}");
    }
}

fn clip_request(launch: Launch) -> Option<VideoRequest> {
    match launch {
        Launch::ExternalClip(path) => Some(VideoRequest::OpenExternalClip { path }),
        Launch::Clip(path) => Some(VideoRequest::OpenClip { path }),
        Launch::Record => None,
    }
}

/// Runs the helper until it is done; the process's exit code.
pub fn run(launch: Launch, args: &[String], main_started: Instant) -> u8 {
    let _ = snip_win::set_dpi_awareness();
    let guard = match single_instance(&link::instance_name(), instance_args(&launch, args)) {
        // Not 0: Core tells this apart from a crash and watches the running helper instead.
        Ok(InstanceLaunch::Forwarded) => {
            // A helper can outlive Core. Re-send this launch on the checked pipe.
            if let Some(request) = clip_request(launch) {
                let Some(pipe) = link::core_pipe() else {
                    return 1;
                };
                if !matches!(
                    snip_ipc::send_as::<VideoProtocol>(&video_pipe_name(&pipe), &request, 2000),
                    Ok(VideoReply::Ok)
                ) {
                    return 1;
                }
            }
            return FORWARDED_EXIT;
        }
        Ok(InstanceLaunch::First(g)) => g,
        Err(e) => {
            error!("cannot start: {e}");
            return 1;
        }
    };
    let Some(core_pipe) = link::core_pipe() else {
        return 1;
    };
    // SAFETY: plain call.
    let waker = Waker(unsafe { GetCurrentThreadId() });
    let (tx, rx) = mpsc::channel::<Event>();
    // A window message cannot establish the sender. Discard its payload,
    // including any command that arrived before the server started.
    guard.on_args(|_| {});
    let server = {
        let tx = tx.clone();
        Server::listen_as::<VideoProtocol>(&video_pipe_name(&core_pipe), move |req| {
            let wait = if matches!(req, VideoRequest::Finish) {
                FINISH_WAIT
            } else {
                REPLY_WAIT
            };
            let (reply_tx, reply_rx) = mpsc::channel();
            let asked = Asked::new(req, reply_tx, Instant::now(), wait);
            let event = match asked.queued(link::data_dir) {
                Ok(event) => event,
                Err(refused) => return refused,
            };
            if tx.send(event).is_err() {
                return VideoReply::Refused {
                    reason: "The video helper is closing".into(),
                };
            }
            waker.wake();
            reply_rx.recv_timeout(wait).unwrap_or(VideoReply::Refused {
                reason: "The video helper did not answer".into(),
            })
        })
    };
    let server = match server {
        Ok(s) => s,
        Err(e) => {
            error!("cannot listen on the helper's pipe: {e:?}");
            return 1;
        }
    };
    link::init(core_pipe);
    // A recording helper warms the recorder's device on its own thread first, so it is
    // made at the same time as the UI renderer's below; the encoder warms once the renderer
    // is there, so loading its DLLs does not hold up the helper's ready time.
    let (ui_ready, ui_ready_rx) = mpsc::channel::<()>();
    let (prewarm, expect) = match launch {
        Launch::Record => spawn_prewarm_thread(Some(ui_ready_rx)).unzip(),
        Launch::Clip(_) | Launch::ExternalClip(_) => (None, None),
    };
    let renderer = match GraphicsDevice::new()
        .map_err(|e| e.to_string())
        .and_then(|g| {
            if matches!(launch, Launch::Clip(_) | Launch::ExternalClip(_)) {
                // Start the player's device while the renderer and window are
                // being made. The clip worker takes it or retries as usual if
                // either the thread or the device could not start.
                let _ = std::thread::Builder::new()
                    .name("facet-clip-device".into())
                    .spawn(media_device);
            }
            Renderer::with_device(g.device()).map_err(|e| e.to_string())
        }) {
        Ok(r) => r,
        Err(e) => {
            warn!("no video device ({e}); painting on a plain one");
            match Renderer::new(Backend::Hardware) {
                Ok(r) => r,
                Err(e) => {
                    error!("no renderer: {e}");
                    return 1;
                }
            }
        }
    };
    drop(ui_ready);
    log_ready(&launch, main_started);
    let clip = match &launch {
        Launch::Clip(path) => Some((path.clone(), false)),
        Launch::ExternalClip(path) => Some((path.clone(), true)),
        Launch::Record => None,
    };
    let mut app = App::new(Rc::new(renderer), tx, rx, waker, main_started);
    if let Some((path, external)) = clip {
        let answer = app.open_video(path, external);
        info!(accepted = matches!(answer, VideoReply::Ok), "clip launch");
    } else {
        // The media device and the encoder warming since the start,
        // during the 3-4 s `ahead` window while Core waits for the user to click Start.
        app.prewarmed = prewarm;
        app.expect = expect;
        app.warm_due = true;
        app.watch_due = true;
    }
    // Deferred past `open_clip` so clip cold open does not contend with the leftover sweep.
    sweep_leftovers();
    app.run();
    server.stop();
    link::flush(LAST_REPORT_WAIT);
    drop(guard);
    0
}

/// The media device the pre-warm thread makes, handed over once made.
type Prewarmed = Receiver<Result<Arc<MediaDevice>, MediaError>>;
type Selection = (snip_geometry::Size, u8);
/// To the pre-warm thread: the size and rate, or None when the overlay closes.
type Expecting = Sender<Option<Selection>>;

/// A thread that makes the process's media device ([`media_device`]: the recorder's, kept
/// afterwards for the clip player and the trim strip), hands it over at once (the receiver
/// returned; `None` without a thread), then warms the encoder on the same device
/// ([`warm_encoder`]) once `ui_ready` says the UI renderer is made (or is dropped; at most
/// [`PREWARM_UI_WAIT`] later). A prepare that comes meanwhile waits for the warm-up only if
/// its writer is for the same size and rate (bounded; otherwise it makes its own).
///
/// The sender returned takes the size and rate Core says the selection would record
/// ([`VideoRequest::Expect`]): the writer kept is made again for the latest one, one at a
/// time, until the sender is dropped (at Start).
fn spawn_prewarm_thread(ui_ready: Option<Receiver<()>>) -> Option<(Prewarmed, Expecting)> {
    let (tx, rx) = mpsc::channel();
    let (expect_tx, expect_rx) = mpsc::channel::<Option<Selection>>();
    let spawned = std::thread::Builder::new()
        .name("facet-rec-prewarm".into())
        .spawn(move || {
            let t0 = Instant::now();
            let r = media_device();
            info!(
                ms = t0.elapsed().as_millis() as u64,
                ok = r.is_ok(),
                "recorder device pre-warmed"
            );
            let media = r.as_ref().ok().map(Arc::clone);
            let _ = tx.send(r);
            let Some(media) = media else {
                return;
            };
            if let Some(ui) = ui_ready {
                let _ = ui.recv_timeout(PREWARM_UI_WAIT);
            }
            let first = latest(&expect_rx, None);
            let mut last_attempt = None;
            // An early cancellation also rules out warming the last recording's size.
            if first != Some(None) {
                let t = Instant::now();
                last_attempt = first
                    .flatten()
                    .filter(|&(size, _)| uses_hardware_encoder(size))
                    .or_else(last_record_size);
                let warm = match last_attempt {
                    Some((size, fps)) => warm_encoder_for(media.device(), size, fps),
                    None => warm_encoder(media.device()),
                };
                info!(
                    ms = t.elapsed().as_millis() as u64,
                    kept_for = ?last_attempt,
                    hardware = warm.as_ref().is_ok_and(|h| *h),
                    error = warm.as_ref().err().map(ToString::to_string),
                    "recorder encoder warmed"
                );
            }
            while let Some((size, fps)) = next_selection(
                &expect_rx,
                &mut last_attempt,
                snip_media::release_warm_encoder,
            ) {
                let t = Instant::now();
                let Some(warm) = warm_selection(&mut last_attempt, (size, fps), || {
                    warm_encoder_for(media.device(), size, fps)
                }) else {
                    continue;
                };
                info!(
                    ms = t.elapsed().as_millis() as u64,
                    w = size.w,
                    h = size.h,
                    fps,
                    hardware = warm.as_ref().is_ok_and(|h| *h),
                    error = warm.as_ref().err().map(ToString::to_string),
                    "recorder encoder made again for the selection"
                );
            }
        });
    spawned.ok().map(|_| (rx, expect_tx))
}

/// Only this thread creates or releases speculative writers. A cancellation
/// received during a slow creation runs as soon as that creation returns.
fn next_selection(
    rx: &Receiver<Option<Selection>>,
    last_attempt: &mut Option<Selection>,
    release: impl Fn(),
) -> Option<Selection> {
    while let Ok(first) = rx.recv() {
        if let Some(selection) = latest(rx, Some(first)).flatten() {
            return Some(selection);
        }
        *last_attempt = None;
        release();
    }
    None
}

/// A different hardware selection releases the old writer even if making its
/// replacement fails. Suppress repeats of the last attempt, not the last success.
/// Software sizes leave the hardware writer alone.
fn warm_selection(
    last_attempt: &mut Option<Selection>,
    selection: Selection,
    make: impl FnOnce() -> Result<bool, MediaError>,
) -> Option<Result<bool, MediaError>> {
    if !uses_hardware_encoder(selection.0) || *last_attempt == Some(selection) {
        return None;
    }
    *last_attempt = Some(selection);
    Some(make())
}

/// The newest of `first` and what `rx` holds now (older ones are passed over).
fn latest<T>(rx: &Receiver<T>, first: Option<T>) -> Option<T> {
    let mut newest = first;
    while let Ok(t) = rx.try_recv() {
        newest = Some(t);
    }
    newest
}

/// The file in Core's data folder that holds the last recording's size and rate, for the
/// next helper's encoder warm-up ([`warm_encoder_for`]): `<width> <height> <fps>`.
const RECORD_SIZE_FILE: &str = "recorder-size.txt";

/// The text [`RECORD_SIZE_FILE`] holds for a recording at `size` and `fps`.
fn record_size_text(size: snip_geometry::Size, fps: u8) -> String {
    format!("{} {} {fps}", size.w, size.h)
}

/// [`record_size_text`] read back; `None` for anything else or an empty size.
fn parse_record_size(text: &str) -> Option<(snip_geometry::Size, u8)> {
    let mut parts = text.split_whitespace().map(str::parse::<u32>);
    let (w, h, fps) = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    let fps = u8::try_from(fps).ok().filter(|&f| f > 0)?;
    (w > 0 && h > 0 && parts.next().is_none()).then_some((snip_geometry::Size { w, h }, fps))
}

/// Reads the remembered recording size and rate from `dir`, if large enough for a
/// pre-warmed hardware writer ([`uses_hardware_encoder`]).
fn last_record_size_in(dir: &Path) -> Option<(snip_geometry::Size, u8)> {
    let path = dir.join(RECORD_SIZE_FILE);
    parse_record_size(&std::fs::read_to_string(path).ok()?)
        .filter(|&(size, _)| uses_hardware_encoder(size))
}

/// The last recording's size and rate ([`RECORD_SIZE_FILE`]), if there was one large enough
/// for a pre-warmed hardware writer ([`uses_hardware_encoder`]).
fn last_record_size() -> Option<(snip_geometry::Size, u8)> {
    last_record_size_in(&link::data_dir()?)
}

/// Keeps the prepared capture `size` (made even) and `fps` in `dir` for the next helper's
/// hardware warm-up, unless they are kept already or the size records in software
/// ([`uses_hardware_encoder`]).
fn remember_record_size_in(dir: &Path, size: snip_geometry::Size, fps: u8) {
    let size = even_size(size);
    if !uses_hardware_encoder(size) {
        return;
    }
    if last_record_size_in(dir) == Some((size, fps)) {
        return;
    }
    if let Err(e) = std::fs::write(dir.join(RECORD_SIZE_FILE), record_size_text(size, fps)) {
        warn!("cannot keep the recording's size for the next warm-up: {e}");
    }
}

/// Keeps the actual prepared capture `size` and `fps` for the next helper's hardware warm-up.
fn remember_record_size(size: snip_geometry::Size, fps: u8) {
    let Some(dir) = link::data_dir() else {
        return;
    };
    remember_record_size_in(&dir, size, fps);
}

/// A loop turn longer than this during the countdown's first [`SLOW_TURN_WINDOW`] is logged
/// ([`App::trace_turn`]): three frames at 240 Hz.
const SLOW_TURN: Duration = Duration::from_millis(12);
const SLOW_TURN_WINDOW: Duration = Duration::from_millis(1000);
const SLOW_TURNS_LOGGED: u8 = 6;

/// How long the pre-warm waits for the UI renderer before it warms the encoder anyway.
const PREWARM_UI_WAIT: Duration = Duration::from_secs(1);

struct App {
    renderer: Rc<Renderer>,
    /// The clip windows open; the helper stays while one is.
    clips: Vec<ClipWindow>,
    /// Keep a temporary clip at the checked name until the player takes
    /// over. The pipe reply alone only says the worker was started.
    opening: Vec<std::fs::File>,
    /// The clip window of a recording the user stopped, made hidden at the Stop to take the
    /// foreground while it may ([`ClipWindow::open_ahead`]); it joins `clips` once the file
    /// is closed, and goes if the clip does not open for review after all.
    ahead: Option<ClipWindow>,
    session: Session,
    job: Option<RecordJob>,
    geo: Option<Geo>,
    rec: Rec,
    /// The number of the last job begun: a worker's result for another is not applied.
    job_id: u64,
    countdown: Option<Countdown>,
    border: Option<Border>,
    bar: Option<ControlBar>,
    game_hud: Option<GameHud>,
    /// Play the stop chime when the current quiet-game recording ends.
    game_sound_cue: bool,
    follow: Option<Follow>,
    /// When the recording stopped, until the record bar and the border are gone (the log).
    stopped_at: Option<Instant>,
    /// When the recording stopped, until its file is closed (the log).
    finishing_since: Option<Instant>,
    /// The recorded window is minimised: the border and the Recording toolbar are out, and
    /// one made meanwhile (the bar once the recorder is ready; either after a graphics
    /// reset) is made out too.
    away: bool,
    count_start: Option<Instant>,
    /// A recording helper's first turn has yet to warm the countdown ([`App::warm_ahead`]).
    warm_due: bool,
    /// The notices of the user leaving are to be listened to ([`App::watch_session`]).
    watch_due: bool,
    away_watch: Option<snip_win::AwayWatch>,
    /// The slow turns logged for this countdown ([`App::trace_turn`]).
    slow_turns: u8,
    /// The last frame's time in the countdown's, the border's and the record bar's frame,
    /// in ms ([`App::trace_turn`]).
    frame_parts: [f64; 3],
    ticks: u8,
    workers: usize,
    pending_names: Vec<PathBuf>,
    cleanups_due: usize,
    cleanup: Option<Arc<ClipCleanup>>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    waker: Waker,
    look: Look,
    system_sound: bool,
    /// The microphone switch, as shown.
    mic: MicSwitch,
    /// A `Finish` came: the answer goes once the file is closed, then the helper exits
    /// (or stays for its clip windows).
    quitting: Quitting,
    /// Exit at this time while idle.
    idle_exit: Option<Instant>,
    /// Ready to end since then, waiting for a trim to wind down.
    trims_wait: Option<Instant>,
    /// The Save as copies that held the helper at the last look ([`App::should_exit`]).
    saves: usize,
    main_started: Instant,
    /// When the helper was ready to take a job.
    ready_at: Instant,
    /// When the last job came, until its record bar's first frame shows.
    job_at: Option<Instant>,
    /// True once review for the current job was suppressed (quiet game mode or full-screen
    /// app active at Stop/Finished), so `ClipWindow` is never created or focused.
    review_suppressed: bool,
    /// True when `App::frame` already ran during this loop turn (e.g., to paint the initial
    /// frame of newly created windows before reporting state to Core), avoiding a duplicate
    /// back-to-back present in the same turn.
    framed: bool,
    cold_start_logged: bool,
    /// The media device ([`media_device`]) being made at a recording launch, ahead of
    /// `Start`, so the prepare skips cold D3D11 + Media Foundation setup while keeping the
    /// recorder decoupled from the UI renderer.
    prewarmed: Option<Prewarmed>,
    /// To the pre-warm thread: the size and rate the selection would record
    /// ([`VideoRequest::Expect`]). Dropped at Start, which ends the thread's listening.
    expect: Option<Expecting>,
    quit: bool,
}

impl App {
    fn new(
        renderer: Rc<Renderer>,
        tx: Sender<Event>,
        rx: Receiver<Event>,
        waker: Waker,
        main_started: Instant,
    ) -> App {
        let dark = snip_win::is_dark_mode();
        App {
            renderer,
            clips: Vec::new(),
            opening: Vec::new(),
            ahead: None,
            session: Session::new(),
            job: None,
            geo: None,
            rec: Rec::None,
            job_id: 0,
            countdown: None,
            border: None,
            bar: None,
            game_hud: None,
            game_sound_cue: false,
            follow: None,
            stopped_at: None,
            finishing_since: None,
            away: false,
            count_start: None,
            warm_due: false,
            watch_due: false,
            away_watch: None,
            slow_turns: 0,
            frame_parts: [0.0; 3],
            ticks: 0,
            workers: 0,
            pending_names: Vec::new(),
            cleanups_due: 0,
            cleanup: None,
            tx,
            rx,
            waker,
            look: Look {
                dark,
                accent: snip_render::contrast::accent_for_theme(dark),
                animate: snip_win::animations_enabled(),
            },
            system_sound: false,
            mic: MicSwitch::new(false),
            quitting: Quitting::default(),
            idle_exit: Some(Instant::now() + IDLE_EXIT),
            trims_wait: None,
            saves: 0,
            main_started,
            ready_at: Instant::now(),
            job_at: None,
            review_suppressed: false,
            framed: false,
            cold_start_logged: false,
            prewarmed: None,
            expect: None,
            quit: false,
        }
    }

    fn run(&mut self) {
        loop {
            let now = Instant::now();
            let turn_started = now;
            let animating = self.needs_frame(now);
            let waits = if animating {
                transient::request_frame()
            } else {
                transient::FrameWaits::default()
            };
            let handles = waits.as_slice();
            // The first turn of a helper that warms does not wait: a job already there is
            // begun at once, otherwise the warm-up comes before the wait for it.
            let timeout = if self.warm_due {
                0
            } else {
                loop_wait_ms(animating, || {
                    (
                        self.next_due().map(|t| t.saturating_duration_since(now)),
                        self.quiet(now),
                    )
                })
            };
            // SAFETY: the handles live through the call (the frame clock's, never closed).
            let woke: WAIT_EVENT = unsafe {
                MsgWaitForMultipleObjectsEx(
                    (!handles.is_empty()).then_some(handles),
                    timeout,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            let signalled = usize::try_from(woke.0)
                .ok()
                .and_then(|i| handles.get(i).copied());
            let woke_at = Instant::now();
            if !self.pump() {
                break;
            }
            let pumped = Instant::now();
            self.framed = false;
            self.frame_parts = [0.0; 3];
            self.drain();
            self.warm_ahead();
            self.watch_session();
            let drained = Instant::now();
            self.turn();
            let turned = Instant::now();
            let now_needs = !animating && self.needs_frame(turned);
            if !self.framed
                && should_run_frame(animating, woke, handles.len(), signalled, now_needs)
            {
                self.frame();
            }
            self.trace_turn([
                turn_started,
                woke_at,
                pumped,
                drained,
                turned,
                Instant::now(),
            ]);
            if self.should_exit() {
                break;
            }
            self.clean_up_clips();
        }
        self.leave_now();
    }

    /// Once, in a recording helper's first turn, unless a job came with it: paints the
    /// countdown off-screen at the scale of the monitor under the pointer
    /// ([`crate::countdown::warm`]), while Core waits for the user to click Start, so the
    /// countdown's first frame does not make what Direct2D makes the first time. A helper
    /// whose job is there at once (started for it) skips it: the countdown is not held up.
    fn warm_ahead(&mut self) {
        if !std::mem::take(&mut self.warm_due) || self.job.is_some() {
            return;
        }
        let t = Instant::now();
        let mut p = windows::Win32::Foundation::POINT::default();
        // SAFETY: `p` is a live local the call fills in.
        let _ = unsafe { GetCursorPos(&mut p) };
        let spot = Rect {
            left: p.x,
            top: p.y,
            right: p.x + 1,
            bottom: p.y + 1,
        };
        let scale = follow::screen_of(spot).map_or(100, |s| s.scale_percent);
        let (dark, accent) = (self.look.dark, self.look.accent);
        let r = crate::countdown::warm(&self.renderer, scale, dark, accent);
        info!(
            ms = t.elapsed().as_secs_f64() * 1000.0,
            scale,
            ok = r.is_ok(),
            "countdown: warmed ahead"
        );
    }

    /// Listens for the user leaving the PC, from a recording helper's first turn or, in one
    /// started for a clip, from its first recording. Core stops the recording then too; the
    /// helper does it by itself so that it also ends while Core is gone or restarting.
    fn watch_session(&mut self) {
        if !std::mem::take(&mut self.watch_due) || self.away_watch.is_some() {
            return;
        }
        let t = Instant::now();
        let (tx, waker) = (self.tx.clone(), self.waker);
        match snip_win::AwayWatch::start(move |away| {
            if tx.send(Event::Away(away)).is_ok() {
                waker.wake();
            }
        }) {
            Ok(w) => {
                info!(
                    ms = t.elapsed().as_secs_f64() * 1000.0,
                    "listening for a lock"
                );
                self.away_watch = Some(w);
            }
            Err(e) => warn!("cannot listen for a lock ({e}); Core stops the recording"),
        }
    }

    /// Logs a loop turn of the countdown's first [`SLOW_TURN_WINDOW`] that took over
    /// [`SLOW_TURN`] (`marks`: its start, then the end of its wait, pump, drain, turn and
    /// frame), at most [`SLOW_TURNS_LOGGED`] a countdown: whether a hole in the countdown's
    /// animation went to the wait for the compositor's frame (the compositor itself held up)
    /// or to the helper's own work, and to which window's frame.
    fn trace_turn(&mut self, marks: [Instant; 6]) {
        let (Some(start), Some(_)) = (self.count_start, &self.countdown) else {
            return;
        };
        let [t0, woke, pumped, drained, turned, framed] = marks;
        let since_start = framed.saturating_duration_since(start);
        if framed - t0 < SLOW_TURN
            || since_start > SLOW_TURN_WINDOW
            || self.slow_turns >= SLOW_TURNS_LOGGED
        {
            return;
        }
        self.slow_turns += 1;
        let ms = |a: Instant, b: Instant| b.saturating_duration_since(a).as_secs_f64() * 1000.0;
        let [countdown_ms, border_ms, bar_ms] = self.frame_parts;
        info!(
            since_start_ms = since_start.as_millis() as u64,
            wait_ms = ms(t0, woke),
            pump_ms = ms(woke, pumped),
            drain_ms = ms(pumped, drained),
            turn_ms = ms(drained, turned),
            frame_ms = ms(turned, framed),
            countdown_ms,
            border_ms,
            bar_ms,
            "countdown: slow turn"
        );
    }

    /// Windows' theme or accent changed (heard by the bar's or a layer's window): the
    /// countdown, the border and the record bar take it on their next frame. Clip windows
    /// follow it themselves.
    fn theme_changed(&mut self) {
        let animate = snip_win::animations_enabled();
        if animate != self.look.animate {
            info!(animate, "animation effects changed");
            self.look.animate = animate;
            if let Some(b) = &mut self.border {
                b.set_animate(animate);
            }
            if let Some(c) = &mut self.countdown {
                c.set_animate(animate);
            }
            if let Some(b) = &mut self.bar {
                b.set_animate(animate);
            }
        }
        let dark = snip_win::is_dark_mode();
        let accent = snip_render::contrast::accent_for_theme(dark);
        if dark == self.look.dark && accent == self.look.accent {
            return;
        }
        info!(dark, "theme changed");
        self.look.dark = dark;
        self.look.accent = accent;
        if let Some(b) = &mut self.border {
            b.repaint();
        }
        if let Some(c) = &mut self.countdown {
            c.repaint();
        }
        if let Some(b) = &mut self.bar {
            b.set_theme(dark, accent);
        }
        if let Some(h) = &mut self.game_hud {
            h.repaint();
        }
    }

    /// Handles the window messages waiting; false on WM_QUIT.
    fn pump(&mut self) -> bool {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live MSG; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            if msg.hwnd.is_invalid() {
                // A wake-up (WM_APP) or another thread message: nothing to dispatch.
                continue;
            }
            // SAFETY: a message just taken from this thread's queue.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        true
    }

    /// Handles what other threads posted.
    fn drain(&mut self) {
        while let Ok(e) = self.rx.try_recv() {
            match e {
                Event::Request(asked, held) => {
                    if let Some((r, reply)) = asked.live(Instant::now()) {
                        let count = self.clips.len();
                        self.request(r, reply);
                        if self.clips.len() > count {
                            self.opening.extend(held);
                        }
                    }
                }
                Event::Prepared(job, r) => {
                    self.workers = self.workers.saturating_sub(1);
                    self.prepared(job, r);
                }
                Event::StoppedByItself(job, reason) if job == self.job_id => {
                    info!(?reason, "the recording stopped by itself");
                    let _ = self.apply(Cmd::StoppedByItself(reason));
                }
                Event::StoppedByItself(job, reason) => {
                    info!(
                        job,
                        ?reason,
                        "an earlier recording stopped by itself; ignored"
                    );
                }
                Event::Stopped(job, r) => {
                    self.workers = self.workers.saturating_sub(1);
                    if job != self.job_id {
                        warn!(job, "a stop of an earlier recording; ignored");
                        continue;
                    }
                    let _recording_span = info_span!("recording").entered();
                    if let Some(t) = self.finishing_since.take() {
                        info!(
                            since_stop_ms = t.elapsed().as_millis() as u64,
                            "recording stop: the file is closed"
                        );
                    }
                    if self.quitting.waiting()
                        && self.quitting.closing
                        && let Ok(kept) = &r
                        && let Some(data) = link::data_dir()
                        && let Err(e) = quit_receipt(&kept.path, Some(&data))
                    {
                        warn!(kind = ?e.kind(), "record: cannot note a late stop");
                    }
                    let cmd = cmd_for_stop(r);
                    let _ = self.apply(cmd);
                }
                Event::WorkerDone => self.workers = self.workers.saturating_sub(1),
                Event::DecodersGone => self.cleanups_due += 1,
                Event::CleanupDone(done) => {
                    self.cleanup = None;
                    if done {
                        self.cleanups_due -= 1;
                    }
                }
                // As the Stop button; a countdown is discarded. Refused, and nothing to do,
                // with no recording or once Core's own Stop came first.
                Event::Away(why) => {
                    if self.apply(Cmd::Stop).is_ok() {
                        info!(?why, "the recording stops, as the user left the PC");
                    }
                }
            }
        }
        if self.workers == 0
            && (self.session.is_over() || matches!(self.session.state(), RecState::Idle))
            && self.quitting.waiting()
        {
            // Clip windows stay open after Core has gone; the helper ends with the last.
            self.quit = self
                .quitting
                .answer(!self.clips.is_empty(), self.session.state());
        }
    }

    fn request(&mut self, r: VideoRequest, reply: Sender<VideoReply>) {
        let state_reply = |r: Result<RecState, &'static str>| match r {
            Ok(state) => VideoReply::State { state },
            Err(reason) => VideoReply::Refused {
                reason: reason.into(),
            },
        };
        let answer = match r {
            VideoRequest::Start { job } => self.start(job),
            VideoRequest::Stop => state_reply(self.apply(Cmd::Stop)),
            VideoRequest::PauseRecording => state_reply(self.apply(Cmd::Pause)),
            VideoRequest::ResumeRecording => state_reply(self.apply(Cmd::Resume)),
            VideoRequest::Discard => state_reply(self.apply(Cmd::Discard)),
            VideoRequest::SetSound {
                system_sound,
                microphone,
            } => {
                self.set_sound(system_sound, microphone);
                VideoReply::Ok
            }
            VideoRequest::OpenClip { path } => self.open_clip(path),
            VideoRequest::OpenExternalClip { path } => self.open_video(path, true),
            VideoRequest::Expect { target, fps } => {
                self.expect_size(&target, fps);
                VideoReply::Ok
            }
            VideoRequest::CancelExpect => {
                if self.job.is_none()
                    && let Some(tx) = &self.expect
                {
                    let _ = tx.send(None);
                }
                VideoReply::Ok
            }
            VideoRequest::Report => VideoReply::State {
                state: self.session.state().clone(),
            },
            VideoRequest::Finish => {
                self.finish(reply);
                return;
            }
        };
        let _ = reply.send(answer);
    }

    /// Core's word on what Start would record ([`VideoRequest::Expect`]): handed to the
    /// pre-warm thread, which makes the writer kept again for its size. Ignored once a job
    /// came, and by a helper with no pre-warm thread (started for a clip).
    fn expect_size(&mut self, target: &Target, fps: u8) {
        if self.job.is_some() || !matches!(fps, 30 | 60) {
            return;
        }
        let size = snip_media::expected_video_size(target);
        if let Some(tx) = &self.expect
            && tx.send(Some((size, fps))).is_err()
        {
            self.expect = None;
        }
    }

    /// Whether the active job runs in quiet game mode (no recording chrome windows, no
    /// automatic post-Stop clip review).
    fn quiet_game(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.quiet_game)
    }

    /// Elapsed recording duration in ticks at Stop time, read from the live recorder when
    /// available and falling back to the session's last reported progress.
    fn recorded_elapsed(&self, before: &RecState) -> Ticks {
        match &self.rec {
            Rec::Running(r) => r.elapsed(),
            _ => elapsed_of(before)
                .and_then(|ms| Ticks::try_from(ms).ok())
                .map_or(0, |ms| ms.saturating_mul(TICKS_PER_SECOND / 1000)),
        }
    }

    /// Makes the clip window of the recording the user just stopped, hidden, and brings it to
    /// the foreground while the Stop still allows it ([`ClipWindow::open_ahead`]).
    fn review_ahead(&mut self) {
        if self.review_suppressed || self.quiet_game() {
            return;
        }
        let Some(path) = self.job.as_ref().map(|j| j.out_path.clone()) else {
            return;
        };
        if !clip_allowed(&path) {
            return;
        }
        let waker = self.waker;
        let wake: crate::clip_window::Wake = Arc::new(move || waker.wake());
        match ClipWindow::open_ahead(Rc::clone(&self.renderer), path, wake, self.stand_in()) {
            Ok(w) => self.ahead = Some(w),
            Err(e) => warn!("clip: no window at the Stop: {e}"),
        }
    }

    /// What the clip window made at the Stop shows until the clip can play: the recording's
    /// first frame and the time recorded. None for a recording that may be too short to keep
    /// (its window would show only to go), or without a first frame on this device.
    fn stand_in(&self) -> Option<(ID3D11Texture2D, u64)> {
        let Rec::Running(r) = &self.rec else {
            return None;
        };
        let elapsed = r.elapsed();
        if elapsed < TOO_SHORT + STAND_IN_MARGIN {
            return None;
        }
        let texture = r.first_frame_on(&self.renderer.device())?;
        let ms = u64::try_from(elapsed / (TICKS_PER_SECOND / 1000)).unwrap_or(0);
        Some((texture, ms))
    }

    /// Opens the clip the user stopped for review: in the window made at the Stop when it is
    /// this clip's, otherwise as any clip ([`App::open_clip`]).
    fn open_review(&mut self, path: PathBuf) -> VideoReply {
        if self.review_suppressed || self.quiet_game() {
            return VideoReply::Refused {
                reason: "Review suppressed for full-screen application".into(),
            };
        }
        match self.ahead.take() {
            // Shown at the Stop and closed by the user before the clip was there: not again.
            Some(w) if w.closed() && w.shown() => {
                info!("clip: the window shown at the Stop was closed before the clip came");
                VideoReply::Ok
            }
            // One closed meanwhile (an Escape meant for the recorded window reached it, say)
            // is replaced.
            Some(w) if !w.closed() && w.path() == path && path.is_file() => {
                w.finished();
                self.clips.push(w);
                self.idle_exit = None;
                VideoReply::Ok
            }
            _ => self.open_clip(path),
        }
    }

    /// Opens a clip in a clip window: from the pipe's `OpenClip`, the `clip <path>` launch
    /// or a second one. Only a clip of the recordings folder (or of the temporary one) that
    /// exists opens; one already open comes to the front. A recording may run alongside.
    fn open_clip(&mut self, path: PathBuf) -> VideoReply {
        self.open_video(path, false)
    }

    fn open_video(&mut self, path: PathBuf, external: bool) -> VideoReply {
        let allowed = if external {
            snip_win::open_with::media(&path) == Some(snip_win::open_with::Media::Clip)
        } else {
            clip_allowed(&path) && path.is_file()
        };
        if !allowed {
            warn!("open clip: refused");
            return VideoReply::Refused {
                reason: "The clip is not a recording in the recordings folder".into(),
            };
        }
        if let Some(open) = self
            .clips
            .iter()
            .find(|c| !c.closed() && c.path() == path && c.external() == external)
        {
            open.bring_to_front();
            return VideoReply::Ok;
        }
        let waker = self.waker;
        let wake: crate::clip_window::Wake = Arc::new(move || waker.wake());
        let create = if external {
            ClipWindow::open_external
        } else {
            ClipWindow::open
        };
        match create(Rc::clone(&self.renderer), path, wake) {
            Ok(w) => {
                self.clips.push(w);
                self.idle_exit = None;
                VideoReply::Ok
            }
            Err(e) => {
                warn!("open clip: no window: {e}");
                VideoReply::Refused {
                    reason: "The clip window could not open".into(),
                }
            }
        }
    }

    /// Core is quitting: stop and keep the file, answer once it is closed, then exit.
    fn finish(&mut self, reply: Sender<VideoReply>) {
        // Core quits, or the overlay closed without using a helper started ahead (idle).
        info!(state = %state_name(self.session.state()), "Core asks the helper to finish");
        self.quitting.ask(reply);
        self.quitting.closing = matches!(self.session.state(), RecState::Finishing);
        match self.session.state() {
            RecState::Countdown { .. } => {
                let _ = self.apply(Cmd::Discard);
            }
            RecState::Recording { .. } | RecState::Paused { .. } => {
                let _ = self.apply(Cmd::Stop);
            }
            // Finishing: the stop under way answers; Idle or over: answered by `drain`.
            _ => {}
        }
    }

    fn start(&mut self, job: RecordJob) -> VideoReply {
        let _recording_span = info_span!("recording").entered();
        let now = Instant::now();
        // How long the helper had been ready: near 0 for one started for this job.
        info!(
            waited_ms = now.saturating_duration_since(self.ready_at).as_millis() as u64,
            since_main_ms = now.saturating_duration_since(self.main_started).as_millis() as u64,
            "job received"
        );
        if self.session.is_over() && !self.quitting.waiting() {
            // The last recording is over and its windows are still leaving: a new one may
            // start (the session itself takes a Start only when idle).
            self.session = Session::new();
            self.border = None;
            self.bar = None;
            self.countdown = None;
            self.game_hud = None;
            self.game_sound_cue = false;
        }
        if !matches!(self.session.state(), RecState::Idle) {
            return VideoReply::Refused {
                reason: ALREADY_RUNNING.into(),
            };
        }
        // Refresh cached monitor/HDR state in case HDR or displays changed while idle with no
        // top-level windows open.
        snip_win::invalidate_monitors_cache();
        let Some(data) = link::data_dir() else {
            return VideoReply::Refused {
                reason: "Facet's data folder is unknown".into(),
            };
        };
        // Auto-save off: Core names a file in the temporary recordings folder, which it made.
        let folder = if snip_ipc::is_temporary_clip(&job.out_path, &data) {
            snip_ipc::temporary_recordings_folder(&data)
        } else {
            let settings = link::settings();
            match snip_win::recordings_folder(&settings.recording.folder) {
                Ok(f) => f,
                Err(e) => {
                    warn!("no recordings folder: {e}");
                    return VideoReply::Refused {
                        reason: "The recordings folder cannot be used".into(),
                    };
                }
            }
        };
        if let Err(e) = validate(&job, &folder, &data) {
            warn!(?e, "job refused");
            return VideoReply::Refused {
                reason: job_refusal(e).into(),
            };
        }
        // Core names a file it just made, empty, or a free name; a job naming any other file
        // would replace it, and a discard would then delete it.
        if !take_clip_name(&job.out_path, self.workers, &mut self.pending_names) {
            warn!("job refused: its file exists");
            return VideoReply::Refused {
                reason: "The recording's file exists already".into(),
            };
        }
        if let Some(dir) = job.thumbnail_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let quiet_game = job.quiet_game;
        self.job = Some(job.clone());
        self.review_suppressed = false;
        self.system_sound = job.system_sound;
        self.mic = MicSwitch::new(job.microphone);
        self.idle_exit = None;
        self.job_at = (!quiet_game).then_some(now);
        match self.apply(Cmd::Start(job)) {
            Ok(state) => VideoReply::State { state },
            Err(reason) => {
                self.job_at = None;
                VideoReply::Refused {
                    reason: reason.into(),
                }
            }
        }
    }

    /// Applies `cmd` to the session, enters the new state (setting up and painting any
    /// chrome before Core is told), and reports it to Core.
    fn apply(&mut self, cmd: Cmd) -> Result<RecState, &'static str> {
        let before = self.session.state().clone();
        let quiet = matches!(cmd, Cmd::Progress { .. });
        let mut after = self.session.on(cmd)?;
        if before == RecState::Finishing && after == RecState::Finishing {
            // The recorder added its reason to a Stop already in progress.
            // Do not enter Finishing twice or start a second close.
            return Ok(after);
        }
        // Stop both tracks before checking the foreground and creating the review window.
        // Quit has its own stop that skips the remux.
        if matches!(after, RecState::Finishing)
            && !self.quitting.waiting()
            && let Rec::Running(r) = &self.rec
        {
            r.request_stop();
        }
        if self.session.will_review() && self.ahead.is_none() && !self.quitting.waiting() {
            if self.review_suppressed
                || suppress_review(self.quiet_game(), || {
                    link::settings().recording.game_mode
                        && snip_win::full_screen_game_monitor().is_full_screen_game()
                })
            {
                self.review_suppressed = true;
                info!(
                    quiet_game = self.quiet_game(),
                    "clip: review suppressed at Stop (full-screen game or quiet game)"
                );
            } else if should_review_ahead(self.recorded_elapsed(&before)) {
                self.review_ahead();
            } else {
                info!("clip: skipping review_ahead (recording below TOO_SHORT)");
            }
        }
        // A clip the user stopped opens here, in this process, before Core hears of it:
        // Core then shows no notice, and this helper stays for the window. Not while Core
        // quits, and not when quiet game mode or a full-screen game suppresses review.
        // Should the window not open, Core's notice shows at once.
        if let Some(path) = self.session.to_review().map(PathBuf::from)
            && !self.quitting.waiting()
        {
            if self.review_suppressed
                || suppress_review(self.quiet_game(), || {
                    link::settings().recording.game_mode
                        && snip_win::full_screen_game_monitor().is_full_screen_game()
                })
            {
                self.review_suppressed = true;
                info!(
                    quiet_game = self.quiet_game(),
                    "clip: review suppressed at finish; reporting opened = false"
                );
            } else {
                let answer = self.open_review(path);
                info!(
                    accepted = matches!(answer, VideoReply::Ok),
                    "the clip opens for review"
                );
                if matches!(answer, VideoReply::Ok) {
                    after = self.session.opened();
                }
            }
        }
        if !self.session.will_review()
            && let Some(w) = self.ahead.take()
        {
            // Too short, failed, suppressed, or Core quits: no review after all. One already
            // shown leaves as the user's close does: hidden (Windows' close motion), then
            // dropped.
            info!(
                shown = w.shown(),
                "clip: the window made at the Stop is not needed"
            );
            w.close();
        }
        // Run state entry (creating/showing windows and painting their first frame on Start
        // and Record) BEFORE reporting to Core so Core never releases its overlay hold
        // before facet-video's chrome is in place.
        let follow_up = self.enter(&before, &after);
        if !quiet || mic_of(&before) != mic_of(&after) {
            link::report(&after);
        }
        if !quiet {
            info!(state = %state_name(&after), "state");
        }
        if let Some(next) = follow_up {
            let _ = self.apply(next);
        }
        Ok(after)
    }

    fn enter(&mut self, before: &RecState, after: &RecState) -> Option<Cmd> {
        let now = Instant::now();
        let follow_up = match (before, after) {
            (RecState::Idle, RecState::Countdown { .. }) => self.begin(now),
            (RecState::Countdown { .. }, RecState::Recording { .. }) => {
                self.record(now);
                None
            }
            (RecState::Paused { .. }, RecState::Recording { .. }) => {
                if let Rec::Running(r) = &mut self.rec {
                    r.resume();
                }
                self.paused_look(false, now);
                None
            }
            (RecState::Recording { .. }, RecState::Paused { .. }) => {
                if let Rec::Running(r) = &mut self.rec {
                    r.pause();
                }
                self.paused_look(true, now);
                None
            }
            (_, RecState::Finishing) => {
                self.stopped_at = Some(now);
                self.finishing_since = Some(now);
                // If `review_ahead` just focused a clip window, do not let `ControlBar::leave`
                // steal the foreground right back to the previous window.
                self.windows_leave(now, self.ahead.is_none());
                self.stop_recorder()
            }
            (_, RecState::Finished { path, .. }) => {
                if self.game_sound_cue {
                    cue::play(Cue::Stop);
                }
                self.game_sound_cue = false;
                if let Some(hud) = &mut self.game_hud {
                    let temporary = link::data_dir()
                        .is_some_and(|data| snip_ipc::is_temporary_clip(path, &data));
                    let outcome = if temporary {
                        GameHudOutcome::Copied
                    } else if !link::settings().recording.auto_save {
                        GameHudOutcome::SavedAndCopied
                    } else {
                        GameHudOutcome::Saved
                    };
                    hud.finish(outcome, now);
                }
                None
            }
            (_, RecState::TooShort) => {
                if self.game_sound_cue {
                    cue::play(Cue::Stop);
                }
                self.game_sound_cue = false;
                if let Some(hud) = &mut self.game_hud {
                    hud.finish(GameHudOutcome::TooShort, now);
                }
                None
            }
            (_, RecState::Failed { .. }) => {
                self.windows_leave(now, true);
                self.end_recorder(true);
                if self.game_sound_cue {
                    cue::play(Cue::Stop);
                }
                self.game_sound_cue = false;
                if let Some(hud) = &mut self.game_hud {
                    hud.finish(GameHudOutcome::Stopped, now);
                }
                None
            }
            (_, RecState::Discarded) => {
                self.windows_leave(now, true);
                self.end_recorder(false);
                self.game_sound_cue = false;
                if let Some(hud) = &mut self.game_hud {
                    hud.finish(GameHudOutcome::Discarded, now);
                }
                None
            }
            _ => None,
        };
        // Nothing is made for the next recording here: the device this one ran on stays
        // kept ([`media_device`]) for the review and for the next prepare, and making a
        // spare during the clip window's open held up its motion (75-190 ms).
        follow_up
    }

    /// A job began: the border, countdown and record bar (or quiet game HUD) show before
    /// Core hears `RecState::Countdown`, and the recorder is prepared on a worker thread.
    fn begin(&mut self, now: Instant) -> Option<Cmd> {
        let job = self.job.clone()?;
        let cleanup = self.cleanup.as_ref().and_then(ClipCleanup::at_start);
        self.away = false;
        // The count begins once the border and the record bar have had their first frame
        // ([`App::start_count`]).
        if job.quiet_game {
            self.geo = geo_of(&job);
            self.follow = None;
            self.border = None;
            self.countdown = None;
            self.bar = None;
            let settings = link::settings();
            self.game_sound_cue = settings.recording.game_sound_cue;
            if self.game_sound_cue {
                cue::play(Cue::Start);
            }
            self.game_hud = match settings.recording.game_hud {
                GameHudMode::Indicator | GameHudMode::Toast => self.geo.and_then(|g| {
                    let keep_dot = settings.recording.game_hud == GameHudMode::Indicator;
                    match GameHud::new(
                        &self.renderer,
                        g.screen.monitor,
                        g.screen.scale_percent,
                        shortcut_caps_for(&settings),
                        keep_dot,
                        self.look.animate,
                    ) {
                        Ok(mut hud) => {
                            hud.start(now);
                            Some(hud)
                        }
                        Err(e) => {
                            warn!("no game hud: {e}");
                            None
                        }
                    }
                }),
                GameHudMode::Off => None,
            };
        } else {
            self.game_hud = None;
            self.game_sound_cue = false;
            self.geo = geo_of(&job);
            if let Target::Window { hwnd, .. } = job.target {
                self.follow = Follow::start(hwnd);
            }
            if let Some(g) = self.geo {
                let scale = g.screen.scale_percent;
                match Border::new(
                    &self.renderer,
                    g.zone,
                    g.screen.monitor,
                    scale,
                    self.look.animate,
                ) {
                    Ok(mut b) => {
                        if job.countdown {
                            b.set_counting();
                        }
                        b.show(now);
                        self.border = Some(b);
                    }
                    Err(e) => warn!("no border: {e}"),
                }
                if job.countdown {
                    match Countdown::new(
                        &self.renderer,
                        g.zone,
                        g.screen.work,
                        scale,
                        self.look.animate,
                    ) {
                        Ok(c) => self.countdown = Some(c),
                        Err(e) => warn!("no countdown: {e}"),
                    }
                }
            }
            // Unified MorphReveal hand-off for both standard mode (Start bar) and combined
            // capture mode: pre-warm the single record-bar window invisibly at alpha 0.0 and
            // reveal in place as the overlay's 220 ms pill morph settles — zero second-window
            // swap on start and zero blank first-show acrylic frame.
            self.bar_ready();
            if let Some(b) = &mut self.bar {
                if job.bar_reveal_delay_ms > 0 {
                    b.enter_counting_after(
                        Duration::from_millis(u64::from(job.bar_reveal_delay_ms)),
                        now,
                    );
                } else if job.countdown {
                    if job.from_start_bar || !self.look.animate {
                        b.enter_counting_after(Duration::ZERO, now);
                    } else {
                        b.enter_counting(now);
                    }
                } else if job.from_start_bar || !self.look.animate {
                    b.show_primed(now);
                } else {
                    b.show(now);
                }
            }
        }
        let (quiet_game, counting) = (job.quiet_game, job.countdown);
        self.count_start = counting.then_some(now);
        self.slow_turns = 0;
        self.ticks = 0;
        self.job_id += 1;
        let id = self.job_id;
        // The recorder is prepared on a worker on the media device (not the UI's) so WGC,
        // shader conversion, VideoProcessorBlt, and Media Foundation's hardware encoder MFT
        // never share an immediate context with the UI thread's Direct2D renderer. A clip
        // window playing meanwhile decodes on the same device: measured headlessly
        // (2026-12-11, 1080p60 recording beside a 1080p60 or 4K60 clip playing, 3 rounds)
        // it drops no frame either way and submits as fast as on a device of its own.
        let prewarmed = self.prewarmed.take();
        // No writer is made again after this: the job's own is being made.
        self.expect = None;
        let (tx, waker) = (self.tx.clone(), self.waker);
        let spawned = std::thread::Builder::new()
            .name("facet-video-prepare".into())
            .spawn(move || {
                let t0 = Instant::now();
                if let Some(cleanup) = cleanup {
                    drop(
                        cleanup
                            .cancelled
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner),
                    );
                }
                let ready = prewarmed.and_then(|rx| rx.recv().ok()).and_then(Result::ok);
                let r = ready.map_or_else(media_device, Ok).and_then(|media| {
                    Recorder::prepare(&job, media.device(), RecorderHooks::default())
                });
                info!(
                    ms = t0.elapsed().as_millis() as u64,
                    ok = r.is_ok(),
                    "prepare done"
                );
                let prepared_size = r.as_ref().ok().map(Armed::video_size);
                let _ = tx.send(Event::Prepared(id, r));
                waker.wake();
                if let Some(size) = prepared_size {
                    remember_record_size(size, job.fps);
                }
            });
        let follow_up = match spawned {
            Ok(_) => {
                self.workers += 1;
                None
            }
            Err(e) => {
                warn!("no prepare thread: {e}");
                Some(Cmd::Failed(StopReason::EncoderFailed))
            }
        };
        let framing = (!quiet_game || self.game_hud.is_some()) && follow_up.is_none();
        if framing {
            self.frame();
        }
        if counting {
            self.start_count(framing);
        }
        self.watch_due = true;
        follow_up
    }

    /// The count begins now, after the border's and the record bar's first frames (made
    /// first in the same turn, their windows new): the countdown's first frame, painted
    /// with `paint`, comes last in the turn, so nothing after it holds its next frame up
    /// (2026-12-11: they held it up 22-28 ms on a cold helper). The seconds Core hears
    /// count from here too. With the warm-up ([`App::warm_ahead`]) the countdown's early
    /// hole went from 37-59 to 15-25 ms on the screen (2026-12-11).
    fn start_count(&mut self, paint: bool) {
        let Some(c) = &mut self.countdown else {
            return;
        };
        let now = Instant::now();
        c.start(now);
        self.count_start = Some(now);
        if paint && self.frame_countdown(now) {
            self.recover(now);
        }
    }

    /// The prepare of job `job` came back. Only the job counting down now takes it, and
    /// only once: one of an earlier job (discarded during its countdown, its prepare slow)
    /// never arms or fails the next.
    fn prepared(&mut self, job: u64, r: Result<Armed, MediaError>) {
        let counting = matches!(self.session.state(), RecState::Countdown { .. });
        let armed = !matches!(self.rec, Rec::None);
        match fate(r, job, self.job_id, counting, armed) {
            Fate::Arm(armed) => {
                self.rec = Rec::Armed(armed);
                self.bar_ready();
                let _ = self.apply(Cmd::Prepared);
            }
            Fate::Fail(e) => {
                warn!(cause = e.category(), "the recording could not be prepared");
                let _ = self.apply(Cmd::Failed(reason_of(&e)));
            }
            // Another job's, or stopped or discarded meanwhile: thrown away, off this thread.
            Fate::Dispose(Some(armed)) => {
                info!(
                    job,
                    current = self.job_id,
                    "a prepare no longer wanted; thrown away"
                );
                self.spawn_end(Rec::Armed(armed), false);
            }
            Fate::Dispose(None) => info!(job, "a prepare no longer wanted failed"),
        }
    }

    /// The countdown is over and the recorder ready: time 0 is now; the bar's clock starts
    /// (the bar comes in, should it not show since the Start).
    fn record(&mut self, now: Instant) {
        let _recording_span = info_span!("recording").entered();
        if let Rec::Armed(armed) = std::mem::replace(&mut self.rec, Rec::None) {
            let (tx, waker, id) = (self.tx.clone(), self.waker, self.job_id);
            // Runs on the recorder's frame thread: only pass the reason on.
            let mut recorder = armed.start(move |reason| {
                let _ = tx.send(Event::StoppedByItself(id, reason));
                waker.wake();
            });
            let (system, mic) = (self.system_sound, self.mic.wanted());
            if let Some(job) = &self.job
                && (job.system_sound, job.microphone) != (system, mic)
            {
                recorder.set_sound(system, mic);
            }
            self.rec = Rec::Running(recorder);
        }
        info!(
            since_main_ms = self.main_started.elapsed().as_millis() as u64,
            "recording"
        );
        // The dial shows the dot and leaves; the border goes from half to full.
        if let Some(c) = &mut self.countdown {
            c.zero(now);
        }
        if let Some(b) = &mut self.border {
            b.set_paused(false);
        }
        self.bar_ready();
        // From the first frame after its window is made: its entrance is never cut short.
        if let Some(b) = &mut self.bar {
            b.show(Instant::now());
        }
        if !self.quiet_game() {
            self.frame();
        }
    }

    /// Makes the record bar, hidden, unless it is made already (or suppressed in quiet game
    /// mode): at the Start; should that fail, again once the recorder is ready, so the window is not made at time 0 and its
    /// entrance starts on its first frame.
    fn bar_ready(&mut self) {
        if self.quiet_game() || self.bar.is_some() {
            return;
        }
        let Some(g) = self.geo else {
            return;
        };
        let state = self.bar_state();
        match ControlBar::new(
            &self.renderer,
            g.zone,
            g.screen.work,
            g.screen.scale_percent,
            state,
            self.look,
        ) {
            Ok(mut b) => {
                b.set_away(self.away, Instant::now());
                self.bar = Some(b);
            }
            Err(e) => warn!("no record bar: {e}"),
        }
    }

    fn paused_look(&mut self, paused: bool, now: Instant) {
        if let Some(b) = &mut self.border {
            b.set_paused(paused);
        }
        let state = self.bar_state();
        if let Some(b) = &mut self.bar {
            b.set_state(state, now);
        }
        if let Some(h) = &mut self.game_hud {
            h.set_paused(paused, now);
        }
    }

    fn bar_state(&self) -> RecordBarState {
        let (paused, elapsed_ms) = match self.session.state() {
            RecState::Recording { elapsed_ms, .. } => (false, *elapsed_ms),
            RecState::Paused { elapsed_ms, .. } => (true, *elapsed_ms),
            _ => (false, 0),
        };
        RecordBarState {
            paused,
            elapsed_ms,
            system_sound: self.system_sound,
            mic: rec_mic(self.mic.shown()),
        }
    }

    fn set_sound(&mut self, system_sound: bool, microphone: bool) {
        self.system_sound = system_sound;
        self.mic.ask(microphone);
        if let Rec::Running(r) = &mut self.rec {
            r.set_sound(system_sound, microphone);
        }
        // Core hears the asked microphone state at once too.
        if let Some(elapsed_ms) = elapsed_of(self.session.state()) {
            let mic = self.mic.shown();
            let _ = self.apply(Cmd::Progress { elapsed_ms, mic });
        }
        let state = self.bar_state();
        if let Some(b) = &mut self.bar {
            b.set_state(state, Instant::now());
        }
    }

    /// Stops the recorder on a worker: `stop` (finish and remux), or for Core's `Finish`
    /// `stop_without_remux` (the file finished, not remuxed, bounded), so Core is answered
    /// quickly while still reporting the real outcome.
    fn stop_recorder(&mut self) -> Option<Cmd> {
        let _recording_span = info_span!("recording").entered();
        let Rec::Running(recorder) = std::mem::replace(&mut self.rec, Rec::None) else {
            return Some(Cmd::Failed(StopReason::EncoderFailed));
        };
        let (tx, waker, id) = (self.tx.clone(), self.waker, self.job_id);
        let kind = self.quitting.stop_kind();
        let quit_path = self
            .job
            .as_ref()
            .filter(|_| kind == StopKind::DropForQuit)
            .map(|job| job.out_path.clone());
        let stop = stop_worker(
            id,
            kind,
            recorder,
            Recorder::stop,
            move |r| {
                keep_at_quit(
                    quit_path.as_deref(),
                    link::data_dir().as_deref(),
                    |reserve| r.stop_without_remux_after(reserve),
                )
            },
            move |event| {
                let _ = tx.send(event);
                waker.wake();
            },
        );
        // Both the worker and the fallback post one Stopped event. It
        // takes us out of Finishing with the actual clip or failure.
        self.workers += 1;
        if let Err(e) = std::thread::Builder::new()
            .name("facet-video-stop".into())
            .spawn(stop)
        {
            warn!("no stop thread ({e}); finishing the clip without remuxing");
        }
        None
    }

    /// Ends the recorder without a summary: discarded, or kept as it is after a failure.
    fn end_recorder(&mut self, keep: bool) {
        let rec = std::mem::replace(&mut self.rec, Rec::None);
        self.spawn_end(rec, keep);
    }

    fn spawn_end(&mut self, rec: Rec, keep: bool) {
        if matches!(rec, Rec::None) {
            return;
        }
        let (tx, waker) = (self.tx.clone(), self.waker);
        let end = end_worker(move |started| {
            match rec {
                Rec::Running(r) if !keep => r.discard(),
                // Dropping finishes the file (a recorder) or deletes it (armed only).
                other => drop(other),
            }
            if started {
                let _ = tx.send(Event::WorkerDone);
                waker.wake();
            }
        });
        let spawned = std::thread::Builder::new()
            .name("facet-video-end".into())
            .spawn(end);
        match spawned {
            Ok(_) => self.workers += 1,
            Err(e) => warn!("no discard thread: {e}"),
        }
    }

    /// The clip windows open, and the one made at the Stop.
    fn clip_windows(&self) -> impl Iterator<Item = &ClipWindow> {
        self.clips.iter().chain(self.ahead.as_ref())
    }

    fn windows_leave(&mut self, now: Instant, give_focus_back: bool) {
        if let Some(c) = &mut self.countdown {
            c.cancel(now);
        }
        if let Some(b) = &mut self.border {
            b.leave(now);
        }
        if let Some(b) = &mut self.bar {
            if give_focus_back {
                b.leave(now);
            } else {
                b.leave_keeping_foreground(now);
            }
        }
        self.follow = None;
        self.away = false;
    }

    fn recorder_idle(&self) -> bool {
        self.workers == 0
            && matches!(self.rec, Rec::None)
            && (self.session.is_over() || matches!(self.session.state(), RecState::Idle))
    }

    fn wants_clip_cleanup(&self, open: usize, left: usize) -> bool {
        left < open && (left > 0 || !self.recorder_idle())
    }

    fn decoders_gone(&self) -> crate::clip_window::Wake {
        let (tx, waker) = (self.tx.clone(), self.waker);
        Arc::new(move || {
            let _ = tx.send(Event::DecodersGone);
            waker.wake();
        })
    }

    /// Decide after draining requests, including any Start that arrived with
    /// the decoder notification. Never launch a backlog of concurrent trims.
    fn next_cleanup(&mut self) -> Option<Arc<ClipCleanup>> {
        if self.cleanups_due == 0 || self.cleanup.is_some() || !self.recorder_idle() {
            return None;
        }
        let cleanup = Arc::new(ClipCleanup::default());
        self.cleanup = Some(Arc::clone(&cleanup));
        Some(cleanup)
    }

    fn clean_up_clips(&mut self) {
        let Some(cleanup) = self.next_cleanup() else {
            return;
        };
        let (tx, waker) = (self.tx.clone(), self.waker);
        if let Err(e) = std::thread::Builder::new()
            .name("facet-clip-memory".into())
            .spawn(move || {
                let done = cleanup.run(snip_media::give_back_idle_media_memory);
                let _ = tx.send(Event::CleanupDone(done));
                waker.wake();
            })
        {
            self.cleanup = None;
            warn!("clip: no memory cleanup thread: {e}");
        }
    }

    /// The timers, the bar's clicks and the followed window.
    fn turn(&mut self) {
        let now = Instant::now();
        if let Some(start) = self.count_start {
            while self.ticks < crate::session::COUNTDOWN_SECONDS
                && now >= start + SECOND * u32::from(self.ticks + 1)
            {
                self.ticks += 1;
                if self.apply(Cmd::CountdownTick).is_err() {
                    self.count_start = None;
                    break;
                }
            }
        }
        let actions = self
            .bar
            .as_mut()
            .map(|b| b.take_input(now))
            .unwrap_or_default();
        for a in actions {
            self.act(a);
        }
        if follow::take_changed() {
            self.follow_target();
        }
        if crate::layer::take_theme_change() {
            self.theme_changed();
        }
        for c in self.clip_windows() {
            c.turn(now);
        }
        let open = self.clips.len();
        let left = self.clips.iter().filter(|c| !c.closed()).count();
        if self.wants_clip_cleanup(open, left) {
            for c in self.clips.iter().filter(|c| c.closed()) {
                c.after_decoders(self.decoders_gone());
            }
        }
        self.clips.retain(|c| !c.closed());
        // A slow player can show its window before it has opened the
        // file. The load worker stays counted until Player::open returns.
        if !self.opening.is_empty() && crate::clip_window::temp_work_running() == 0 {
            self.opening.clear();
        }
        if open > 0 && self.clips.is_empty() && self.job.is_none() {
            // The last clip window closed and no recording was asked for: done.
            self.idle_exit = Some(now);
        }
        if let Rec::Running(r) = &self.rec {
            let elapsed_ms = u64::try_from(r.elapsed() / (TICKS_PER_SECOND / 1000)).unwrap_or(0);
            let mic = self.mic.heard(mic_state(r.mic_state()));
            let mic_changed = mic_of(self.session.state()) != Some(mic);
            let elapsed_changed = elapsed_of(self.session.state()) != Some(elapsed_ms);
            if mic_changed || elapsed_changed {
                let _ = self.apply(Cmd::Progress { elapsed_ms, mic });
            }
            if mic_changed {
                let state = self.bar_state();
                if let Some(b) = &mut self.bar {
                    b.set_state(state, now);
                }
            }
        }
    }

    fn act(&mut self, a: BarAction) {
        info!(?a, "record bar");
        let _ = match a {
            BarAction::PauseResume => {
                if matches!(self.session.state(), RecState::Paused { .. }) {
                    self.apply(Cmd::Resume)
                } else {
                    self.apply(Cmd::Pause)
                }
            }
            BarAction::Stop => self.apply(Cmd::Stop),
            BarAction::Discard => self.apply(Cmd::Discard),
            BarAction::SystemSound => {
                self.set_sound(!self.system_sound, self.mic.wanted());
                Ok(self.session.state().clone())
            }
            BarAction::Microphone => {
                self.set_sound(self.system_sound, !self.mic.wanted());
                Ok(self.session.state().clone())
            }
        };
    }

    /// The recorded window moved, resized, or was minimised or restored.
    fn follow_target(&mut self) {
        let Some(Target::Window { hwnd, .. }) = self.job.as_ref().map(|j| j.target.clone()) else {
            return;
        };
        let spot = follow::spot(hwnd);
        if let Spot::At(zone) = spot
            && !self.away
            && self.geo.is_some_and(|g| g.zone == zone)
        {
            return;
        }
        let away = !matches!(spot, Spot::At(_));
        let now = Instant::now();
        if let Spot::At(zone) = spot
            && let Ok(screen) = follow::screen_of(zone)
        {
            self.geo = Some(Geo { zone, screen });
            let scale = screen.scale_percent;
            if let Some(b) = &mut self.border {
                b.follow(zone, screen.monitor, scale);
            }
            if let Some(b) = &mut self.bar {
                b.follow(zone, screen.work, scale, now);
            }
            if let Some(c) = &mut self.countdown {
                c.follow(zone, screen.work, scale);
            }
        }
        if !matches!(spot, Spot::Gone) {
            self.away = away;
            if let Some(b) = &mut self.border {
                b.set_away(away, now);
            }
            if let Some(b) = &mut self.bar {
                b.set_away(away, now);
            }
            if let Some(c) = &mut self.countdown {
                c.set_away(away);
            }
        }
    }

    fn needs_frame(&self, now: Instant) -> bool {
        self.countdown.as_ref().is_some_and(|c| c.needs_frame(now))
            || self.border.as_ref().is_some_and(|b| b.needs_frame(now))
            || self.bar.as_ref().is_some_and(|b| b.needs_frame(now))
            || self.game_hud.as_ref().is_some_and(|h| h.needs_frame(now))
            || self.clip_windows().any(|c| c.needs_frame(now))
    }

    fn next_due(&self) -> Option<Instant> {
        let now = Instant::now();
        let clip = self.clip_windows().filter_map(|c| c.next_due(now)).min();
        let tick = self
            .count_start
            .filter(|_| self.ticks < crate::session::COUNTDOWN_SECONDS)
            .map(|s| s + SECOND * u32::from(self.ticks + 1));
        [
            tick,
            self.bar.as_ref().and_then(ControlBar::next_due),
            self.game_hud.as_ref().and_then(|h| h.next_due(now)),
            self.idle_exit,
            // The recording's progress (the microphone's state) is looked at twice a second.
            matches!(self.rec, Rec::Running(_)).then(|| now + SECOND / 2),
            clip,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// One frame of each window that needs one.
    fn frame(&mut self) {
        self.framed = true;
        let now = Instant::now();
        let mut failed = false;
        self.frame_parts = [0.0; 3];
        let part = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        failed |= self.frame_countdown(now);
        let t = Instant::now();
        if let Some(b) = &mut self.border
            && b.needs_frame(now)
            && let Err(e) = b.frame(now, self.look.accent)
        {
            warn!("border: {e}");
            failed = true;
        }
        self.frame_parts[1] = part(t);
        let elapsed = match self.session.state() {
            RecState::Recording { elapsed_ms, .. } | RecState::Paused { elapsed_ms, .. } => {
                *elapsed_ms
            }
            _ => 0,
        };
        let mic_peak = match &self.rec {
            Rec::Running(r) => r.mic_level().peak(),
            _ => 0.0,
        };
        let t = Instant::now();
        if let Some(b) = &mut self.bar
            && b.needs_frame(now)
            && let Err(e) = b.frame(&self.renderer, now, elapsed, mic_peak)
        {
            warn!("record bar: {e}");
            failed = true;
        }
        self.frame_parts[2] = part(t);
        if let Some(h) = &mut self.game_hud
            && h.needs_frame(now)
            && let Err(e) = h.frame(now, self.look.dark)
        {
            warn!("game hud: {e}");
            failed = true;
        }
        if let Some(job_at) = self.job_at
            && self.bar.as_ref().is_some_and(ControlBar::on_screen)
        {
            self.job_at = None;
            info!(
                since_job_ms = job_at.elapsed().as_millis() as u64,
                process_ms = process_age_ms(),
                "record bar: first frame shown"
            );
        }
        for c in self.clip_windows() {
            if c.needs_frame(now) {
                c.frame(now);
            }
        }
        if let Some(stop) = self.stopped_at
            && self.bar.as_ref().is_none_or(|b| b.gone(now))
            && self.border.as_ref().is_none_or(|b| b.gone(now))
        {
            self.stopped_at = None;
            info!(
                since_stop_ms = stop.elapsed().as_millis() as u64,
                "recording stop: the record bar and the border are gone"
            );
        }
        if failed {
            self.recover(now);
        }
    }

    /// The countdown's frame at `now`, should it need one; true when its paint failed.
    fn frame_countdown(&mut self, now: Instant) -> bool {
        let Some(c) = &mut self.countdown else {
            return false;
        };
        if !c.needs_frame(now) {
            return false;
        }
        let t = Instant::now();
        let failed = match c.frame(now, self.look.dark, self.look.accent) {
            Ok(true) if !self.cold_start_logged => {
                self.cold_start_logged = true;
                info!(
                    process_ms = process_age_ms(),
                    since_main_ms = self.main_started.elapsed().as_millis() as u64,
                    "countdown: \"3\" shown (cold start)"
                );
                false
            }
            Ok(_) => false,
            Err(e) => {
                warn!("countdown: {e}");
                true
            }
        };
        self.frame_parts[0] = t.elapsed().as_secs_f64() * 1000.0;
        failed
    }

    /// After a failed paint: a new device if it was lost, and new windows on it.
    fn recover(&mut self, now: Instant) {
        match self.renderer.recover_if_lost() {
            Ok(true) => info!("graphics device recovered"),
            Ok(false) => {}
            Err(e) => {
                warn!("graphics device not recovered: {e}");
                return;
            }
        }
        let Some(g) = self.geo else {
            return;
        };
        let scale = g.screen.scale_percent;
        let (renderer, away) = (&self.renderer, self.away);
        let counting = matches!(self.session.state(), RecState::Countdown { .. });
        if self
            .border
            .as_ref()
            .is_some_and(|b| !b.usable_with(renderer))
        {
            self.border = Border::new(renderer, g.zone, g.screen.monitor, scale, false)
                .ok()
                .map(|mut b| {
                    if counting {
                        b.set_counting();
                    }
                    b.show(now);
                    b.set_away(away, now);
                    b
                });
        }
        if self
            .countdown
            .as_ref()
            .is_some_and(|c| !c.usable_with(renderer))
        {
            self.countdown = None;
        }
        if self
            .game_hud
            .as_ref()
            .is_some_and(|h| !h.usable_with(renderer))
        {
            self.game_hud = None;
        }
        if self.bar.as_ref().is_some_and(|b| !b.usable_with(renderer)) {
            // One made during the countdown waits hidden, as the one it replaces did.
            let entered = self.bar.as_ref().is_some_and(ControlBar::entered);
            let state = self.bar_state();
            let look = Look {
                animate: false,
                ..self.look
            };
            self.bar = ControlBar::new(renderer, g.zone, g.screen.work, scale, state, look)
                .ok()
                .map(|mut b| {
                    b.set_away(away, now);
                    if entered {
                        b.show(now);
                        b.set_counting(counting, now);
                    }
                    b
                });
        }
    }

    /// Whether the loop ends: [`App::ready_to_exit`], once every Save as copy has ended
    /// (or stalled and been cut), and once the clip windows' other work that owns a
    /// temporary file has ended (closing a window cancels its trim or GIF export; an opening
    /// clip's remux is waited for), within [`TRIM_WAIT`], then cut; never while a closed
    /// window's notice is being handed to Windows.
    fn should_exit(&mut self) -> bool {
        use crate::clip_window::{
            cut_temp_work, notices_open, saves_holding, temp_work_cut, temp_work_running,
        };
        // A Save as copy holds the helper to its end, whatever its window does (it is cut
        // only when it stalls: `saves_holding`).
        let saves = saves_holding(Instant::now());
        self.saves = saves;
        let ready = self.ready_to_exit() && notices_open() == 0 && saves == 0;
        let step = end_step(
            ready,
            temp_work_running(),
            &mut self.trims_wait,
            Instant::now(),
        );
        match step {
            EndStep::Stay => {
                // Not ending after all (a window opened, a message shows): work runs again.
                if !ready && temp_work_cut() {
                    cut_temp_work(false);
                }
                false
            }
            EndStep::Cut => {
                if !temp_work_cut() {
                    warn!("the clip windows' work still runs; it is cut");
                    cut_temp_work(true);
                }
                false
            }
            EndStep::Exit => true,
        }
    }

    /// Whether nothing can change without waking the loop, so it needs no look once a second
    /// ([`idle_wait_ms`]): only clip windows open and still (their workers wake the loop when
    /// done; their timers are in [`App::next_due`]), no recording, worker, Save as copy,
    /// notice or temporary file's work under way, and not ending.
    fn quiet(&self, now: Instant) -> bool {
        use crate::clip_window::{notices_open, temp_work_running};
        !self.clips.is_empty()
            && !self.quit
            && !self.quitting.waiting()
            && self.recorder_idle()
            && self.saves == 0
            && self.trims_wait.is_none()
            && self.countdown.as_ref().is_none_or(|c| !c.running())
            && self.border.as_ref().is_none_or(|b| b.gone(now))
            && self.bar.as_ref().is_none_or(|b| b.gone(now))
            && self.game_hud.as_ref().is_none_or(|h| h.is_gone(now))
            && temp_work_running() == 0
            && notices_open() == 0
    }

    fn ready_to_exit(&self) -> bool {
        if self.quit {
            return true;
        }
        if !self.clips.is_empty() {
            return false;
        }
        let now = Instant::now();
        if matches!(self.session.state(), RecState::Idle) {
            return self.idle_exit.is_some_and(|t| now >= t) && self.workers == 0;
        }
        // Over: once the windows have left and the workers are done (an open clip window
        // keeps the helper: above).
        self.session.is_over()
            && self.workers == 0
            && self.border.as_ref().is_none_or(|b| b.gone(now))
            && self.bar.as_ref().is_none_or(|b| b.gone(now))
            && self.countdown.as_ref().is_none_or(|c| !c.running())
            && self.game_hud.as_ref().is_none_or(|h| h.is_gone(now))
    }

    /// The loop ended: anything still recording is finished and kept.
    fn leave_now(&mut self) {
        if !matches!(self.rec, Rec::None) {
            warn!("leaving with a recorder: its file is finished as it is");
            self.rec = Rec::None;
        }
        self.bar = None;
        self.border = None;
        self.countdown = None;
        if let Some(h) = &mut self.game_hud {
            h.hide();
        }
        self.game_hud = None;
        self.game_sound_cue = false;
        self.follow = None;
        self.ahead = None;
        self.clips.clear();
        self.quitting.answer(false, self.session.state());
        info!(state = %state_name(self.session.state()), "facet-video ends");
    }
}

/// The recording a departing Core asked us to keep has no review window
/// or copy. Publish a receipt on the stop worker, before finishing the file.
/// A countdown and a discard never enter this path.
fn keep_at_quit<T>(
    path: Option<&Path>,
    data: Option<&Path>,
    finish: impl FnOnce(&mut dyn FnMut()) -> Result<T, MediaError>,
) -> Result<T, MediaError> {
    let mut pending = None;
    let result = finish(&mut || {
        pending = path
            .filter(|p| {
                data.is_some_and(|d| {
                    p.parent() == Some(snip_ipc::temporary_recordings_folder(d).as_path())
                        && snip_ipc::is_temporary_clip(p, d)
                })
            })
            .and_then(|p| match quit_receipt(p, None) {
                Ok(f) => f,
                Err(e) => {
                    warn!(kind = ?e.kind(), "record: cannot note a clip at Quit");
                    None
                }
            });
    });
    if let Some(record) = pending
        && result.is_err()
    {
        // Even a refused removal of the rejected recording must not turn
        // it into a clip for the next Core to offer.
        retire_quit_receipt(&record);
    }
    result
}

/// Retire only the file we created, even if another program tries to
/// replace it. A folder may allow writing without granting deletion.
fn retire_quit_receipt(record: &std::fs::File) {
    if crate::clip_file::remove(record).is_err()
        && let Err(e) = record.set_len(0).and_then(|()| record.sync_all())
    {
        warn!(kind = ?e.kind(), "record: cannot retire the quit receipt");
    }
}

/// The volume, file ID and creation time distinguish a later recording of
/// the same name. Keep the receipt locked until the stop worker returns.
/// The matching reader lives in Core's record_flow.
fn quit_receipt(path: &Path, late: Option<&Path>) -> std::io::Result<Option<std::fs::File>> {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{Error, ErrorKind, Write};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE,
    };

    let invalid = || Error::from(ErrorKind::InvalidData);
    // A copy remux can replace the file after Core's wait has expired.
    // Leave the final identity before reporting Finished, only if Core
    // has already taken its unfinished note and missed this file.
    if let Some(data) = late
        && (path.parent() != Some(&snip_ipc::temporary_recordings_folder(data))
            || !snip_ipc::is_temporary_clip(path, data)
            || data.join("unfinished-recording.txt").try_exists()?)
    {
        return Ok(None);
    }
    // Query metadata without requesting access to the encoder's open bytes.
    let clip = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let id = crate::clip_file::recording_id(&clip)?.ok_or_else(invalid)?;
    let (file, mut bytes) = if let Some(data) = late {
        let file = data.join(format!("quit-{id}.clip"));
        if file.try_exists()? {
            return Ok(None);
        }
        let made = clip.metadata()?.creation_time();
        (
            file,
            format!("{made}\n{}", path.to_str().ok_or_else(invalid)?).into_bytes(),
        )
    } else {
        let name = path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(invalid)?;
        let folder = path.parent().ok_or_else(invalid)?.join("Offers");
        std::fs::create_dir_all(&folder)?;
        let dir = std::fs::symlink_metadata(&folder)?;
        if !dir.is_dir() || dir.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(invalid());
        }
        (
            folder.join(format!("{id}.clip")),
            format!("Facet quit 1\n{name}\n{id}\n").into_bytes(),
        )
    };
    let mut take = File::options();
    take.create_new(true).write(true).share_mode(0);
    let mut record = match take
        .access_mode(FILE_GENERIC_WRITE.0 | DELETE.0)
        .open(&file)
    {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            take.access_mode(FILE_GENERIC_WRITE.0).open(&file)?
        }
        result => result?,
    };
    // Reserve the time and its complement even on a nearly full disk.
    bytes.extend_from_slice(&[0; 16]);
    if let Err(e) = record.write_all(&bytes).and_then(|()| record.sync_all()) {
        retire_quit_receipt(&record);
        return Err(e);
    }
    Ok(Some(record))
}

/// How a recording's stop ends its recorder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopKind {
    /// `Recorder::stop`: the file finished and remuxed, a summary and a thumbnail.
    Finish,
    /// Core is quitting: `Recorder::stop_without_remux` (the file finished without remuxing
    /// or thumbnail work, bounded), so Core is answered quickly while keeping the real result.
    DropForQuit,
}

fn stop_worker<R>(
    id: u64,
    stop_kind: StopKind,
    recorder: R,
    stop: impl FnOnce(R) -> Result<Summary, MediaError>,
    stop_for_quit: impl FnOnce(R) -> Result<Summary, MediaError>,
    report: impl FnOnce(Event),
) -> impl FnOnce() {
    end_worker(move |started| {
        // Without a worker, finish in the same bounded way as Recorder's
        // drop, keeping its result instead of losing it on a spawn error.
        let result = match (started, stop_kind) {
            (true, StopKind::Finish) => stop(recorder),
            _ => stop_for_quit(recorder),
        };
        report(Event::Stopped(id, result));
    })
}

/// Converts a recorder stop outcome (`Recorder::stop` or `Recorder::stop_without_remux`) into
/// the session command to apply.
fn cmd_for_stop(result: Result<Summary, MediaError>) -> Cmd {
    match result {
        Ok(s) => {
            info!(
                duration_ms = s.duration / (TICKS_PER_SECOND / 1000),
                frames = s.frames_written,
                dropped = s.frames_dropped,
                remux_ms = s.remux_ms,
                "recording saved"
            );
            Cmd::Finished(s)
        }
        Err(MediaError::TooShort) => Cmd::TooShort,
        Err(e) => {
            warn!(cause = e.category(), "the recording could not be finished");
            Cmd::Failed(reason_of(&e))
        }
    }
}

/// Core's `Finish`: its answer waiting, and how a stop ends the recorder meanwhile.
#[derive(Default)]
struct Quitting {
    reply: Option<Sender<VideoReply>>,
    for_quit: bool,
    /// An ordinary Stop was already remuxing when Core asked.
    closing: bool,
}

impl Quitting {
    /// Core is quitting: answer `reply` once the file is closed.
    fn ask(&mut self, reply: Sender<VideoReply>) {
        self.reply = Some(reply);
        self.for_quit = true;
    }

    /// Whether Core waits for its answer.
    fn waiting(&self) -> bool {
        self.reply.is_some()
    }

    /// Answers Core, if it waits. True when the helper leaves now: no clip window open
    /// (`clips_open` false). Staying for its clips, the helper is Core's again: should Core
    /// start and record through it, that stop finishes the file as usual.
    fn answer(&mut self, clips_open: bool, state: &RecState) -> bool {
        let Some(reply) = self.reply.take() else {
            return false;
        };
        // Core's event loop has stopped. A discard (even if deletion
        // failed) or a review that beat Quit must reach it in this reply.
        let answer = match state {
            RecState::Discarded
            | RecState::TooShort
            | RecState::Failed { .. }
            | RecState::Finished { opened: true, .. } => VideoReply::State {
                state: state.clone(),
            },
            _ => VideoReply::Ok,
        };
        let _ = reply.send(answer);
        if clips_open {
            self.for_quit = false;
        }
        !clips_open
    }

    /// How a stop ends the recorder now.
    fn stop_kind(&self) -> StopKind {
        if self.for_quit {
            StopKind::DropForQuit
        } else {
            StopKind::Finish
        }
    }
}

/// The time recorded of a running state.
fn elapsed_of(s: &RecState) -> Option<u64> {
    match s {
        RecState::Recording { elapsed_ms, .. } | RecState::Paused { elapsed_ms, .. } => {
            Some(*elapsed_ms)
        }
        _ => None,
    }
}

// A terminal state may carry video and thumbnail paths.
fn state_name(s: &RecState) -> &'static str {
    match s {
        RecState::Idle => "Idle",
        RecState::Countdown { .. } => "Countdown",
        RecState::Recording { .. } => "Recording",
        RecState::Paused { .. } => "Paused",
        RecState::Finishing => "Finishing",
        RecState::Finished { .. } => "Finished",
        RecState::TooShort => "TooShort",
        RecState::Discarded => "Discarded",
        RecState::Failed { .. } => "Failed",
    }
}

/// The microphone of a running state.
fn mic_of(s: &RecState) -> Option<snip_ipc::MicState> {
    match s {
        RecState::Recording { mic, .. } | RecState::Paused { mic, .. } => Some(*mic),
        _ => None,
    }
}

/// The zone and screen of `job`: a zone as given; a window where it is now.
fn geo_of(job: &RecordJob) -> Option<Geo> {
    let (zone, monitor) = match &job.target {
        Target::Zone { monitor, rect } => (Rect::from(*rect), Some(Rect::from(*monitor))),
        Target::Window { hwnd, bounds } => match follow::spot(*hwnd) {
            Spot::At(r) => (r, None),
            _ => (Rect::from(*bounds), None),
        },
    };
    match follow::screen_of(zone) {
        Ok(mut screen) => {
            if let Some(m) = monitor {
                screen.monitor = m;
            }
            Some(Geo { zone, screen })
        }
        Err(e) => {
            warn!("no screen for the zone: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn a_new_core_cannot_reuse_a_name_while_an_old_prepare_can_remove_it() {
        let dir = TestDir::new("waiting-prepare");
        let path = dir.join("clip.mp4");
        let other = dir.join("another.mp4");
        let mut pending = Vec::new();
        assert!(take_clip_name(&path, 0, &mut pending));
        assert!(take_clip_name(&other, 1, &mut pending));
        // The new Core took both empty names after the old one let go.
        std::fs::File::create_new(&path).unwrap();
        std::fs::File::create_new(&other).unwrap();
        assert!(!take_clip_name(&path, 2, &mut pending));
        assert!(!take_clip_name(&other, 1, &mut pending));
        assert!(take_clip_name(&path, 0, &mut pending));
        std::fs::write(&path, b"recorded").unwrap();
        assert!(!take_clip_name(&path, 0, &mut pending));
        assert_eq!(std::fs::read(path).unwrap(), b"recorded");
    }

    #[test]
    fn discard_does_not_depend_on_the_worker_starting() {
        for started in [false, true] {
            let calls = std::cell::RefCell::new(Vec::new());
            let work = end_worker(|on_worker| {
                calls.borrow_mut().push("discard");
                if on_worker {
                    calls.borrow_mut().push("done");
                }
            });
            assert!(calls.borrow().is_empty());
            if started {
                work();
            } else {
                drop(work);
            }
            let expected: &[&str] = if started {
                &["discard", "done"]
            } else {
                &["discard"]
            };
            assert_eq!(calls.into_inner(), expected);
        }
    }

    fn clip_helper() -> App {
        let renderer = Renderer::new(Backend::Software).unwrap();
        let (tx, rx) = mpsc::channel();
        App::new(Rc::new(renderer), tx, rx, Waker(0), Instant::now())
    }

    fn clip_job() -> RecordJob {
        let zone = snip_ipc::PixelRect {
            left: 0,
            top: 0,
            right: 640,
            bottom: 480,
        };
        RecordJob {
            target: Target::Zone {
                monitor: zone,
                rect: zone,
            },
            fps: 60,
            system_sound: false,
            microphone: false,
            pointer: false,
            countdown: false,
            out_path: PathBuf::from("unused.mp4"),
            thumbnail_path: PathBuf::from("unused.png"),
            review: false,
            from_start_bar: true,
            bar_reveal_delay_ms: 0,
            quiet_game: false,
        }
    }

    fn summary() -> Summary {
        Summary {
            path: PathBuf::from("unused.mp4"),
            duration: 2 * TICKS_PER_SECOND,
            frames_written: 120,
            frames_dropped: 0,
            encoder: snip_media::EncoderKind::Hardware,
            without_sound: false,
            thumbnail: None,
            remux_ms: 0,
            first_frame_at: Some(0),
            stopped: StopReason::User,
        }
    }

    fn finish_session(app: &mut App) {
        app.session.on(Cmd::Finished(summary())).unwrap();
    }

    #[test]
    fn a_short_automatic_stop_reports_its_cause() {
        for reason in [
            StopReason::TargetClosed,
            StopReason::DisplayLost,
            StopReason::DiskFull,
            StopReason::WriteFailed,
            StopReason::User,
        ] {
            let mut s = Session::new();
            s.on(Cmd::Start(clip_job())).unwrap();
            s.on(Cmd::Prepared).unwrap();
            let (stop, expected) = if reason == StopReason::User {
                (Cmd::Stop, RecState::TooShort)
            } else {
                (Cmd::StoppedByItself(reason), RecState::Failed { reason })
            };
            s.on(stop).unwrap();
            assert_eq!(
                s.on(cmd_for_stop(Err(MediaError::TooShort))).unwrap(),
                expected
            );
            assert!(s.to_review().is_none());
        }
    }

    #[test]
    fn a_finished_job_does_not_prevent_clip_cleanup() {
        let mut app = clip_helper();
        app.job = Some(clip_job());
        app.session.on(Cmd::Start(clip_job())).unwrap();
        app.session.on(Cmd::Prepared).unwrap();
        app.session.on(Cmd::Stop).unwrap();
        finish_session(&mut app);
        assert!(app.job.is_some() && app.session.is_over());
        assert!(app.wants_clip_cleanup(2, 1), "finished job blocked cleanup");
        let last = crate::clip_window::hold_cancelled_strip(Some(app.decoders_gone()));
        app.drain();
        assert!(app.next_cleanup().is_none());
        last();
        app.drain();
        let cleanup = app.next_cleanup().unwrap();
        assert!(app.next_cleanup().is_none());
        assert!(cleanup.run(|| assert!(cleanup.at_start().is_some())));
        app.tx.send(Event::CleanupDone(true)).unwrap();
        app.drain();
        assert!(app.next_cleanup().is_none());
    }

    #[test]
    fn a_slow_strip_must_not_trim_during_the_next_recording() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static TRIMS: AtomicUsize = AtomicUsize::new(0);
        fn trim() {
            TRIMS.fetch_add(1, Ordering::SeqCst);
        }
        let mut app = clip_helper();
        assert!(app.wants_clip_cleanup(2, 1));
        let finish_strip = crate::clip_window::hold_cancelled_strip(Some(app.decoders_gone()));
        assert_eq!(TRIMS.load(Ordering::SeqCst), 0);
        app.job = Some(clip_job());
        app.session.on(Cmd::Start(clip_job())).unwrap();
        assert!(matches!(
            app.session.on(Cmd::Prepared).unwrap(),
            RecState::Recording { .. }
        ));
        finish_strip();
        app.drain();
        assert_eq!(app.cleanups_due, 1);
        assert!(app.next_cleanup().is_none());
        assert_eq!(TRIMS.load(Ordering::SeqCst), 0, "trim ran while recording");
        app.session.on(Cmd::Pause).unwrap();
        assert!(app.next_cleanup().is_none());
        app.session.on(Cmd::Stop).unwrap();
        assert!(app.next_cleanup().is_none());
        finish_session(&mut app);
        assert!(app.next_cleanup().unwrap().run(trim));
        app.tx.send(Event::CleanupDone(true)).unwrap();
        app.drain();
        assert!(app.next_cleanup().is_none());
        assert_eq!(TRIMS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_prepare_that_beats_a_queued_clip_cleanup_defers_it_until_all_workers_finish() {
        let mut app = clip_helper();
        app.tx.send(Event::DecodersGone).unwrap();
        app.drain();
        let cleanup = app.next_cleanup().unwrap();
        app.session.on(Cmd::Start(clip_job())).unwrap();
        app.workers = 1;
        assert!(cleanup.at_start().is_none());
        let done = cleanup.run(|| panic!("Start got there first"));
        assert!(!done);
        app.tx.send(Event::CleanupDone(done)).unwrap();
        app.drain();
        assert!(app.next_cleanup().is_none());
        app.session.on(Cmd::Discard).unwrap();
        assert!(
            app.next_cleanup().is_none(),
            "discarded prepare still running"
        );
        app.tx.send(Event::WorkerDone).unwrap();
        app.drain();
        assert!(app.next_cleanup().unwrap().run(|| {}));
    }

    #[test]
    fn a_writer_completed_after_overlay_close_is_released_before_the_next_warm_up() {
        let selection = (snip_geometry::Size { w: 1280, h: 720 }, 60);
        let (tx, rx) = mpsc::channel();
        let mut last = None;
        let writers = std::cell::Cell::new(0);
        let _ = warm_selection(&mut last, selection, || {
            tx.send(None).unwrap(); // overlay closes while the writer is being made
            writers.set(1);
            Ok(true)
        });
        drop(tx);
        assert_eq!(writers.get(), 1);
        assert_eq!(next_selection(&rx, &mut last, || writers.set(0)), None);
        assert_eq!(
            writers.get(),
            0,
            "late writer still held by the clip helper"
        );
        assert!(warm_selection(&mut last, selection, || Ok(true)).is_some());
    }

    #[test]
    fn a_failed_replacement_no_longer_has_the_previous_writer() {
        let a = (snip_geometry::Size { w: 1280, h: 720 }, 60);
        let b = (snip_geometry::Size { w: 960, h: 540 }, 60);
        for failure in [Ok(false), Err(MediaError::Unsupported("test encoder"))] {
            let mut last = Some(a);
            assert!(warm_selection(&mut last, b, || failure).is_some());
            assert!(warm_selection(&mut last, b, || unreachable!()).is_none());
            assert!(
                matches!(warm_selection(&mut last, a, || Ok(true)), Some(Ok(true))),
                "making B released A, so returning to A must make it again"
            );
            assert!(warm_selection(&mut last, a, || unreachable!()).is_none());
        }
    }

    #[test]
    fn a_software_selection_preserves_the_writer_but_a_rate_change_replaces_it() {
        let size = snip_geometry::Size { w: 1280, h: 720 };
        let tiny = snip_geometry::Size { w: 64, h: 64 };
        let mut last = Some((size, 60));
        assert!(warm_selection(&mut last, (tiny, 60), || unreachable!()).is_none());
        assert!(warm_selection(&mut last, (size, 60), || unreachable!()).is_none());
        assert!(warm_selection(&mut last, (size, 30), || Ok(true)).is_some());
        assert_eq!(last, Some((size, 30)));
    }

    #[test]
    fn a_closed_clip_gives_its_memory_back_if_the_helper_stays() {
        let mut app = clip_helper();
        assert!(app.wants_clip_cleanup(2, 1));
        assert!(!app.wants_clip_cleanup(1, 0), "the process ends");
        assert!(!app.wants_clip_cleanup(2, 2), "none closed");
        assert!(!app.wants_clip_cleanup(0, 0));
        app.session.on(Cmd::Start(clip_job())).unwrap();
        assert!(app.wants_clip_cleanup(1, 0), "recording keeps the helper");
        assert!(app.wants_clip_cleanup(2, 1));
        app.tx.send(Event::DecodersGone).unwrap();
        app.drain();
        assert!(app.next_cleanup().is_none(), "the job is preparing");
    }

    #[test]
    fn ready_event_omits_the_clip_path() {
        let events = snip_win::run_log::events(|| {
            log_ready(
                &Launch::Clip(PathBuf::from("D:/private-sentinel.mp4")),
                Instant::now(),
            );
            log_ready(&Launch::Record, Instant::now());
        });
        assert_eq!(events.matches("facet-video ready").count(), 2);
        assert!(!events.contains("private-sentinel"));
    }

    /// A lock, sleep, disconnect or display-off ends the recording in the helper itself, with
    /// no Core to ask for it (Core gone or restarting); a Core that comes back is told where
    /// the recording is.
    #[test]
    fn the_helper_stops_by_itself_when_the_user_leaves() {
        use snip_win::Away;
        let job = RecordJob {
            countdown: true,
            ..clip_job()
        };
        for away in [
            Away::Locked,
            Away::Disconnected,
            Away::Suspending,
            Away::DisplayOff,
        ] {
            let mut app = clip_helper();
            // Nobody records yet: nothing happens.
            assert!(app.tx.send(Event::Away(away)).is_ok());
            app.drain();
            assert_eq!(app.session.state(), &RecState::Idle);
            // The session alone counts down: no window, no recorder.
            assert!(app.session.on(Cmd::Start(job.clone())).is_ok());
            let (reply, answer) = mpsc::channel();
            app.request(VideoRequest::Report, reply);
            assert_eq!(
                answer.try_recv().ok(),
                Some(VideoReply::State {
                    state: app.session.state().clone()
                })
            );
            assert!(matches!(app.session.state(), RecState::Countdown { .. }));
            assert!(app.tx.send(Event::Away(away)).is_ok());
            app.drain();
            assert_eq!(app.session.state(), &RecState::Discarded, "{away:?}");
        }
    }

    /// With only still clip windows open the loop sleeps until it is woken or something is
    /// due, never waking once a second for nothing; while something may change without
    /// waking it, it still looks once a second.
    #[test]
    fn a_quiet_loop_waits_for_its_next_due_time_only() {
        assert_eq!(idle_wait_ms(None, true), INFINITE);
        assert_eq!(idle_wait_ms(Some(Duration::from_secs(30)), true), 30_000);
        assert_eq!(idle_wait_ms(Some(Duration::ZERO), true), 1);
        assert_ne!(idle_wait_ms(Some(Duration::MAX), true), INFINITE);
        assert_eq!(idle_wait_ms(None, false), LOOK_MS);
        assert_eq!(idle_wait_ms(Some(Duration::from_secs(30)), false), LOOK_MS);
        assert_eq!(idle_wait_ms(Some(Duration::from_millis(250)), false), 250);
    }

    /// Ready to end, the helper still waits while a clip window's trim winds down (so the
    /// trim removes its temporary file), at most `TRIM_WAIT`; not ready, it never ends.
    #[test]
    fn the_helper_waits_for_a_trim_before_it_ends() {
        use EndStep::{Cut, Exit, Stay};
        let t0 = Instant::now();
        let mut since = None;
        assert_eq!(end_step(false, 0, &mut since, t0), Stay);
        assert_eq!(end_step(true, 0, &mut since, t0), Exit);
        // Work still running (a trim, a Save as copy, a remux): it waits.
        assert_eq!(end_step(true, 1, &mut since, t0), Stay);
        assert_eq!(end_step(true, 1, &mut since, t0 + TRIM_WAIT / 2), Stay);
        // The work ended: at once.
        assert_eq!(end_step(true, 0, &mut since, t0 + TRIM_WAIT / 2), Exit);
        // Work that does not end: cut at the limit, then given a moment to clean up.
        let mut since = None;
        assert_eq!(end_step(true, 1, &mut since, t0), Stay);
        assert_eq!(end_step(true, 1, &mut since, t0 + TRIM_WAIT), Cut);
        assert_eq!(end_step(true, 0, &mut since, t0 + TRIM_WAIT), Exit);
        assert_eq!(
            end_step(true, 1, &mut since, t0 + TRIM_WAIT + CUT_WAIT),
            Exit
        );
        // No longer ready: the wait starts again next time.
        assert_eq!(end_step(false, 1, &mut since, t0 + TRIM_WAIT), Stay);
        assert_eq!(since, None);
    }

    /// The prepare of a recording discarded during its countdown comes
    /// back in the next recording's countdown; it is thrown away, never armed, and its
    /// failure fails nothing.
    #[test]
    fn a_prepare_of_an_earlier_job_is_disposed_of_not_adopted() {
        let ok = |v: u8| -> Result<u8, &str> { Ok(v) };
        assert_eq!(fate(ok(1), 1, 2, true, false), Fate::Dispose(Some(1)));
        assert_eq!(
            fate(Err::<u8, _>("slow"), 1, 2, true, false),
            Fate::Dispose(None)
        );
        // Its own job's: armed, or its failure ends the job.
        assert_eq!(fate(ok(2), 2, 2, true, false), Fate::Arm(2));
        assert_eq!(fate(Err::<u8, _>("x"), 2, 2, true, false), Fate::Fail("x"));
        // Never over a recorder already armed or running, nor after the countdown.
        assert_eq!(fate(ok(2), 2, 2, true, true), Fate::Dispose(Some(2)));
        assert_eq!(fate(ok(2), 2, 2, false, false), Fate::Dispose(Some(2)));
    }

    /// The folders Core names come first and are kept; without them the
    /// helper has none (outside a test copy's `SNIP_DATA_DIR`), so it writes nothing.
    #[test]
    fn the_folders_core_names_are_used_and_none_are_guessed() {
        let a = |s: &[&str]| parse_command(&s.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        let Ok((folders, launch)) = a(&[
            "--data",
            r"C:\L\snip",
            "--settings",
            r"C:\R\snip\settings.toml",
            "clip",
            r"C:\v\a.mp4",
        ]) else {
            panic!("not read");
        };
        assert_eq!(launch, Launch::Clip(PathBuf::from(r"C:\v\a.mp4")));
        assert_eq!(folders.data_dir(None), Some(PathBuf::from(r"C:\L\snip")));
        assert_eq!(
            folders.settings_path(None),
            Some(PathBuf::from(r"C:\R\snip\settings.toml"))
        );
        let Ok((none, launch)) = a(&["record"]) else {
            panic!("not read");
        };
        assert_eq!(launch, Launch::Record);
        assert_eq!(none.data_dir(None), None);
        assert_eq!(none.settings_path(None), None);
        // A test copy's folder.
        let t = PathBuf::from(r"D:\t");
        assert_eq!(none.data_dir(Some(t.clone())), Some(t.clone()));
        assert_eq!(
            none.settings_path(Some(t.clone())),
            Some(t.join("settings.toml"))
        );
        assert!(a(&["--data", r"C:\x", "--data", r"C:\y", "record"]).is_err());
    }

    #[test]
    fn windows_review_forwarded_arguments_must_not_open_external_files() {
        let args = ["external-clip".to_owned(), r"D:\file.mp4".to_owned()];
        assert!(matches!(
            parse_command(&args),
            Ok((_, Launch::ExternalClip(_)))
        ));
        for command in ["clip", "external-clip"] {
            let words = [command.into(), args[1].clone()];
            let (_, launch) = parse_command(&words).unwrap();
            assert!(instance_args(&launch, &words).is_empty());
            let expected = PathBuf::from(&args[1]);
            assert_eq!(
                clip_request(launch),
                Some(if command == "clip" {
                    VideoRequest::OpenClip { path: expected }
                } else {
                    VideoRequest::OpenExternalClip { path: expected }
                })
            );
        }
    }

    /// Re-review N2: "forwarded" has a code of its own: none of the helper's other codes
    /// (0 done, 1 cannot start, 2 bad arguments), not the C runtime's `abort()` (3), not a
    /// panic out of `main` (101). Core reads a crash as one.
    #[test]
    fn forwarded_has_an_exit_code_nothing_else_uses() {
        assert!(![0, 1, 2, 3, 101].contains(&u32::from(FORWARDED_EXIT)));
    }

    #[test]
    fn an_explorer_launch_is_a_separate_read_only_request() {
        let path = r"D:\Film clips\Una città.mp4";
        assert_eq!(
            parse_args(&["external-clip".into(), path.into()]),
            Ok(Launch::ExternalClip(PathBuf::from(path)))
        );
        assert!(parse_args(&["external-clip".into(), path.into(), "record".into()]).is_err());
    }

    #[test]
    fn the_command_line_is_read() {
        let a = |s: &[&str]| parse_args(&s.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(a(&["record"]), Ok(Launch::Record));
        assert!(a(&["record", "--standby"]).is_err());
        assert_eq!(
            a(&["clip", r"C:\v\a.mp4"]),
            Ok(Launch::Clip(PathBuf::from(r"C:\v\a.mp4")))
        );
        assert!(a(&[]).is_err());
        assert!(a(&["record", "--other"]).is_err());
    }

    #[test]
    fn a_temporary_open_stays_pinned_if_core_exits_before_dispatch() {
        use std::fs;
        let data = crate::test_dir::TestDir::new("quit-handoff");
        let data = std::path::absolute(data.as_ref()).unwrap();
        let folder = snip_ipc::temporary_recordings_folder(&data);
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("Screen Recording 2026-12-30 131342.mp4");
        let moved = folder.join("moved.mp4");
        fs::write(&path, b"offered").unwrap();
        let core = crate::clip_file::open_recording(&path, true).unwrap();
        let request = VideoRequest::OpenClip { path: path.clone() };
        let (reply, receiver) = mpsc::channel();
        let queued = Asked::new(request, reply, Instant::now(), REPLY_WAIT)
            .queued(|| Some(data.clone()))
            .unwrap();
        drop(receiver);
        drop(core);
        assert!(
            fs::rename(&path, &moved).is_err(),
            "replaced before the player took the request"
        );
        drop(queued);
        fs::rename(&path, &moved).unwrap();
        let external = VideoRequest::OpenExternalClip {
            path: moved.clone(),
        };
        let (reply, _) = mpsc::channel();
        let queued = Asked::new(external, reply, Instant::now(), REPLY_WAIT)
            .queued(|| panic!("an external clip never takes the recording route"))
            .unwrap();
        fs::rename(&moved, &path).unwrap();
        drop(queued);
    }

    #[test]
    fn a_request_whose_asker_gave_up_is_dropped_not_acted_on() {
        let t0 = Instant::now();
        let (tx, rx) = mpsc::channel();
        let late = Asked::new(VideoRequest::Stop, tx, t0, REPLY_WAIT);
        // Handled after its connection answered "did not answer": dropped, its answer's way
        // closed.
        assert!(late.live(t0 + REPLY_WAIT).is_none());
        assert!(rx.try_recv().is_err());
        // Still inside its time (less the margin): acted on.
        let (tx, _rx) = mpsc::channel();
        let soon = Asked::new(VideoRequest::Stop, tx, t0, REPLY_WAIT);
        assert!(soon.live(t0 + REPLY_WAIT - REPLY_MARGIN).is_some());
        let (tx, _rx) = mpsc::channel();
        let edge = Asked::new(VideoRequest::Stop, tx, t0, REPLY_WAIT);
        assert!(
            edge.live(t0 + REPLY_WAIT - REPLY_MARGIN + Duration::from_millis(1))
                .is_none()
        );
    }

    /// Core quits while a clip window is open: answered, the helper stays. Core starts
    /// again and records through this helper: that recording's Stop finishes the file
    /// (remux, summary, thumbnail), not the quit's drop.
    #[test]
    fn finish_with_a_clip_open_then_start_and_stop_stops_normally() {
        let mut q = Quitting::default();
        assert_eq!(q.stop_kind(), StopKind::Finish);
        let (tx, rx) = mpsc::channel();
        q.ask(tx);
        // A recording stopped by the Finish itself is dropped, for a quick answer.
        assert_eq!(q.stop_kind(), StopKind::DropForQuit);
        assert!(q.waiting());
        let leaves = q.answer(true, &RecState::Idle);
        assert!(!leaves, "a clip window keeps the helper");
        assert_eq!(rx.try_recv(), Ok(VideoReply::Ok));
        assert!(!q.waiting());
        // Start and Stop from Core started again.
        assert_eq!(q.stop_kind(), StopKind::Finish);
        // With no clip open the helper leaves once Core is answered.
        let (tx, _rx) = mpsc::channel();
        q.ask(tx);
        assert!(q.answer(false, &RecState::Idle));
    }

    #[test]
    fn quit_during_the_ordinary_stop_worker_keeps_the_unreviewed_result() {
        let mut job = clip_job();
        job.review = true;
        let mut session = Session::new();
        session.on(Cmd::Start(job)).unwrap();
        session.on(Cmd::Prepared).unwrap();
        assert_eq!(session.on(Cmd::Stop).unwrap(), RecState::Finishing);
        let mut q = Quitting::default();
        let (tx, rx) = mpsc::channel();
        let mut event = None;
        stop_worker(
            7,
            q.stop_kind(),
            (),
            |()| {
                q.ask(tx);
                assert!(rx.try_recv().is_err());
                Ok(summary())
            },
            |()| unreachable!("Stop chose its worker before Quit"),
            |e| event = Some(e),
        )();
        let Some(Event::Stopped(7, result)) = event else {
            panic!("no stop")
        };
        session.on(cmd_for_stop(result)).unwrap();
        assert!(q.waiting() && session.to_review().is_some());
        assert!(q.answer(false, session.state()));
        assert_eq!(rx.try_recv(), Ok(VideoReply::Ok));
    }

    #[test]
    fn finish_reports_a_discard_or_review_that_beat_quit() {
        for discarded in [false, true] {
            let mut session = Session::new();
            let mut job = clip_job();
            job.review = true;
            session.on(Cmd::Start(job)).unwrap();
            session.on(Cmd::Prepared).unwrap();
            let mut q = Quitting::default();
            let (tx, rx) = mpsc::channel();
            if discarded {
                session.on(Cmd::Discard).unwrap();
            } else {
                session.on(Cmd::Stop).unwrap();
                session.on(Cmd::Finished(summary())).unwrap();
                session.opened();
            }
            q.ask(tx);
            q.answer(!discarded, session.state());
            assert_eq!(
                rx.try_recv(),
                Ok(VideoReply::State {
                    state: session.state().clone()
                })
            );
        }
    }

    #[test]
    fn review_suppression_blocks_quiet_game_and_fullscreen_apps() {
        let mut probed = false;
        assert!(suppress_review(true, || {
            probed = true;
            false
        }));
        assert!(
            !probed,
            "quiet_game short-circuits without probing the foreground app"
        );
        assert!(suppress_review(false, || true));
        assert!(!suppress_review(false, || false));
    }

    #[test]
    fn short_recordings_below_too_short_skip_review_ahead() {
        assert!(!should_review_ahead(0));
        assert!(!should_review_ahead(TOO_SHORT - 1));
        assert!(should_review_ahead(TOO_SHORT));
        assert!(should_review_ahead(TOO_SHORT + STAND_IN_MARGIN));
    }

    #[test]
    fn shortcut_caps_uses_extra_record_when_set_else_record() {
        let mut settings = Settings::default();
        assert_eq!(
            shortcut_caps_for(&settings),
            vec!["Win".to_owned(), "Shift".to_owned(), "R".to_owned()]
        );
        settings.shortcuts.extra_record = Some("Alt+F9".parse().unwrap());
        assert_eq!(
            shortcut_caps_for(&settings),
            vec!["Alt".to_owned(), "F9".to_owned()]
        );
    }

    #[test]
    fn recorder_errors_map_to_their_reasons() {
        assert_eq!(reason_of(&MediaError::TargetGone), StopReason::TargetClosed);
        assert_eq!(reason_of(&MediaError::TooSmall), StopReason::TooSmall);
        assert_eq!(reason_of(&MediaError::DisplayLost), StopReason::DisplayLost);
        assert_eq!(reason_of(&MediaError::DiskFull), StopReason::DiskFull);
        assert_eq!(
            reason_of(&MediaError::Disk("full".into())),
            StopReason::WriteFailed
        );
        assert_eq!(
            reason_of(&MediaError::Encoder("x".into())),
            StopReason::EncoderFailed
        );
        assert_eq!(
            reason_of(&MediaError::NoMediaFeatures),
            StopReason::NoMediaFeatures
        );
    }

    #[test]
    fn should_run_frame_gates_win32_message_wakeups_while_animating() {
        use windows::Win32::Foundation::WAIT_OBJECT_0;

        let waits = transient::request_frame();
        let handles = waits.as_slice();
        let handles_len = handles.len();
        let msg_woke = WAIT_EVENT(WAIT_OBJECT_0.0 + handles_len as u32);
        // Win32 message wakeup (`WAIT_OBJECT_0 + handles_len`) must NEVER bypass FrameClock.
        assert!(!should_run_frame(true, msg_woke, handles_len, None, false));
        assert!(!should_run_frame(true, msg_woke, handles_len, None, true));
        // WAIT_TIMEOUT always runs the due frame.
        assert!(should_run_frame(
            true,
            WAIT_TIMEOUT,
            handles_len,
            None,
            false
        ));
        // FrameClock handle signal runs the frame.
        if let Some(&clock_handle) = handles.first() {
            assert!(should_run_frame(
                true,
                WAIT_OBJECT_0,
                handles_len,
                Some(clock_handle),
                false,
            ));
        }
        // When idle (`animating == false`), a frame runs only if messages/events made
        // `needs_frame` become true (e.g. first-show prime or hover), never on idle wakes.
        assert!(!should_run_frame(false, msg_woke, 0, None, false));
        assert!(should_run_frame(false, msg_woke, 0, None, true));
    }

    #[test]
    fn the_last_recording_size_reads_back_and_nothing_else_does() {
        let size = snip_geometry::Size { w: 1920, h: 1080 };
        assert_eq!(
            parse_record_size(&record_size_text(size, 60)),
            Some((size, 60))
        );
        for bad in [
            "",
            "1920 1080",
            "1920 1080 0",
            "0 1080 60",
            "1920 1080 60 1",
            "a b c",
        ] {
            assert_eq!(parse_record_size(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn remember_record_size_uses_actual_prepared_size_and_skips_software_sizes() {
        let dir = TestDir::new("record-size");

        // A window requested at 160x100 that shrank to 96x48 before capture records in
        // software and must not write a hardware warm-up size.
        remember_record_size_in(&dir, snip_geometry::Size { w: 96, h: 48 }, 60);
        assert!(!dir.join(RECORD_SIZE_FILE).exists());
        assert_eq!(last_record_size_in(&dir), None);

        // A hardware-sized capture is remembered (rounded down to even).
        remember_record_size_in(&dir, snip_geometry::Size { w: 321, h: 201 }, 60);
        assert_eq!(
            last_record_size_in(&dir),
            Some((snip_geometry::Size { w: 320, h: 200 }, 60))
        );

        // A later software-sized capture leaves the remembered hardware size alone.
        remember_record_size_in(&dir, snip_geometry::Size { w: 96, h: 48 }, 30);
        assert_eq!(
            last_record_size_in(&dir),
            Some((snip_geometry::Size { w: 320, h: 200 }, 60))
        );

        // A file containing a software-only size is ignored when reading back.
        std::fs::write(dir.join(RECORD_SIZE_FILE), "96 48 60").unwrap();
        assert_eq!(last_record_size_in(&dir), None);
    }

    #[test]
    fn finish_after_core_left_records_the_remux_even_with_offers_blocked() {
        use std::fs;
        use std::os::windows::fs::MetadataExt;
        let data = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target/tmp")
            .join(format!("quit-late-{}", std::process::id()));
        let dir = snip_ipc::temporary_recordings_folder(&data);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Screen Recording 2026-12-30 131342.mp4");
        fs::write(&path, b"fragmented").unwrap();
        fs::write(dir.join("Offers"), b"occupied").unwrap();
        let note = data.join("unfinished-recording.txt");
        fs::write(&note, b"reserved").unwrap();
        assert!(quit_receipt(&path, Some(&data)).unwrap().is_none());
        fs::remove_file(note).unwrap();
        let temp = path.with_extension("tmp");
        fs::write(&temp, b"closed").unwrap();
        fs::rename(temp, &path).unwrap();
        let receipt = quit_receipt(&path, Some(&data)).unwrap().unwrap();
        assert!(quit_receipt(&path, Some(&data)).unwrap().is_none());
        drop(receipt);
        let record = fs::read_dir(&data)
            .unwrap()
            .flatten()
            .find(|f| f.file_type().unwrap().is_file())
            .unwrap();
        let made = path.metadata().unwrap().creation_time();
        let mut bytes = format!("{made}\n{}", path.display()).into_bytes();
        bytes.extend_from_slice(&[0; 16]);
        assert_eq!(fs::read(record.path()).unwrap(), bytes);
        assert_eq!(fs::read(dir.join("Offers")).unwrap(), b"occupied");
        assert!(
            quit_receipt(&data.join("saved.mp4"), Some(&data))
                .unwrap()
                .is_none()
        );
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn only_a_kept_temporary_clip_leaves_a_receipt_at_quit() {
        use std::fs;
        let data = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target")
            .join("tmp")
            .join(format!("quit-receipt-{}", std::process::id()));
        fs::create_dir_all(data.parent().unwrap()).unwrap();
        fs::create_dir(&data).unwrap();
        let dir = snip_ipc::temporary_recordings_folder(&data);
        fs::create_dir(&dir).unwrap();
        let name = "Screen Recording 2026-12-30 131342.mp4";
        let saved = data.join(name);
        fs::write(&saved, b"saved").unwrap();
        keep_at_quit(Some(&saved), Some(&data), |reserve| {
            reserve();
            Ok(())
        })
        .unwrap();
        assert!(!data.join("Offers").exists());
        let path = dir.join(name);
        fs::write(&path, b"recording").unwrap();
        let offers = dir.join("Offers");
        let mut receipt = None;
        keep_at_quit(Some(&path), Some(&data), |reserve| {
            reserve();
            // The writer is still closing. The note already exists, but
            // another Core cannot claim the clip yet.
            let record = fs::read_dir(&offers)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            assert!(fs::File::open(&record).is_err());
            receipt = Some(record);
            Ok(())
        })
        .unwrap();
        let record = receipt.unwrap();
        let id = record.file_stem().unwrap().to_str().unwrap();
        assert_eq!(id.len(), 40);
        let mut bytes = format!("Facet quit 1\n{name}\n{id}\n").into_bytes();
        bytes.extend_from_slice(&[0; 16]);
        assert_eq!(fs::read(&record).unwrap(), bytes);
        fs::write(&record, b"unrelated").unwrap();
        keep_at_quit(Some(&path), Some(&data), |reserve| {
            reserve();
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&record).unwrap(), b"unrelated");
        fs::remove_file(&record).unwrap();
        let result = keep_at_quit(Some(&path), Some(&data), |reserve| {
            reserve();
            Err::<(), _>(MediaError::TooShort)
        });
        assert!(matches!(result, Err(MediaError::TooShort)));
        assert!(!record.exists());
        fs::remove_dir_all(data).unwrap();
    }

    /// Bug 3: on shutdown (`StopKind::DropForQuit`), a zero-sample clip that was rejected
    /// and deleted must not produce `RecState::Finished` with a nonexistent path; it must
    /// report the real stop result (failure / `TooShort` / real `Summary`).
    #[test]
    fn shutdown_stop_reports_failure_instead_of_kept_when_clip_was_rejected() {
        for (kind, started) in [
            (StopKind::DropForQuit, true),
            (StopKind::DropForQuit, false),
            (StopKind::Finish, false),
        ] {
            let kept = summary();
            for (result, want) in [
                (
                    Err(MediaError::Encoder("no video frames were captured".into())),
                    Cmd::Failed(StopReason::EncoderFailed),
                ),
                (Err(MediaError::DiskFull), Cmd::Failed(StopReason::DiskFull)),
                (Err(MediaError::TooShort), Cmd::TooShort),
                (Ok(kept.clone()), Cmd::Finished(kept)),
            ] {
                let mut event = None;
                let stop = stop_worker(
                    7,
                    kind,
                    (),
                    |()| panic!("the remux must run only on a worker during an ordinary stop"),
                    |()| result,
                    |e| event = Some(e),
                );
                if started {
                    stop();
                } else {
                    drop(stop);
                }
                let Some(Event::Stopped(7, stopped)) = event else {
                    panic!("expected Event::Stopped for {want:?}");
                };
                assert_eq!(cmd_for_stop(stopped), want);
            }
        }
    }

    #[test]
    fn an_ordinary_stop_on_a_worker_still_finishes_the_clip_for_review() {
        let mut event = None;
        let stop = stop_worker(
            4,
            StopKind::Finish,
            (),
            |()| Ok(summary()),
            |()| panic!("ordinary Stop must finish the clip for review"),
            |e| event = Some(e),
        );
        stop();
        assert!(matches!(event, Some(Event::Stopped(4, Ok(_)))));
    }

    #[test]
    fn the_countdown_warms_off_screen() {
        let Ok(renderer) = Renderer::new(Backend::Software) else {
            panic!("no software renderer");
        };
        for scale in [100, 150, 250] {
            assert!(crate::countdown::warm(&renderer, scale, true, [215, 120, 0, 255]).is_ok());
        }
    }
}
