//! Starting the recording helper, `facet-video.exe`, and talking to it
//! over its own pipe ([`video_pipe_name`]). Nothing here waits on Core's UI thread: the
//! helper's exit is waited for on a thread of its own, and every request goes out on one
//! worker thread, in order.

use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use snip_ipc::{
    IpcError, VideoProtocol, VideoReply, VideoRequest, send_as, send_as_if, video_pipe_name,
};
use snip_win::WinError;
use tracing::warn;
use windows::Win32::Foundation::{E_FAIL, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

/// The helper's file name, beside facet.exe, as `ui_helper`'s `facet-ui.exe`.
pub const VIDEO_HELPER: &str = "facet-video.exe";

/// How long a request waits for its pipe to appear: the helper just started makes it within
/// a few tens of milliseconds.
const PIPE_APPEARS: Duration = Duration::from_secs(1);
/// Initial backoff between pipe-connect retries while a freshly spawned helper starts up,
/// doubling up to [`PIPE_RETRY`].
const PIPE_RETRY_INITIAL: Duration = Duration::from_millis(2);
/// Maximum gap between two tries meanwhile.
const PIPE_RETRY: Duration = Duration::from_millis(20);

fn next_pipe_retry(current: Duration) -> Duration {
    current.saturating_mul(2).min(PIPE_RETRY)
}
/// How long one exchange with the helper may take.
const SEND_TIMEOUT_MS: u32 = 2000;
/// How long the exchange for `Finish` may take: as long as Core waits for it as it quits
/// (`record_flow::FINISH_WAIT`), since the helper answers only once the file is closed.
const FINISH_TIMEOUT_MS: u32 = crate::record_flow::FINISH_WAIT.as_millis() as u32;

/// How long the exchange for `Report` may take: a Start asked for meanwhile waits behind it.
const REPORT_TIMEOUT_MS: u32 = 500;

/// How long the exchange for `r` may take.
fn send_timeout_ms(r: &VideoRequest) -> u32 {
    match r {
        VideoRequest::Finish => FINISH_TIMEOUT_MS,
        VideoRequest::Report => REPORT_TIMEOUT_MS,
        _ => SEND_TIMEOUT_MS,
    }
}
/// `CREATE_NO_WINDOW`: the helper is a windows program; no console flashes up for it.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The helper in facet.exe's own folder. Never a path found elsewhere (the `PATH`, the
/// working folder, a message): only the program installed beside this one is started.
pub fn video_helper_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(VIDEO_HELPER))
}

/// The arguments that tell the helper the folders Core uses: its data folder (logs,
/// thumbnails) and its settings file. They come before the command (`record`, `clip`).
pub(crate) fn folder_args(data_dir: &Path, settings_file: &Path) -> Vec<String> {
    vec![
        snip_ipc::HELPER_DATA_ARG.to_owned(),
        data_dir.to_string_lossy().into_owned(),
        snip_ipc::HELPER_SETTINGS_ARG.to_owned(),
        settings_file.to_string_lossy().into_owned(),
    ]
}

/// Starts the helper with these arguments: [`start_video_helper`] in the product. Swapped in
/// tests, which count the starts and never start a process. It may run on a worker thread
/// (a start ahead of the job, off the UI thread).
pub type VideoLauncher = Box<dyn Fn(&[&str]) -> Result<VideoChild, WinError> + Send + Sync>;

/// A started helper. It keeps the process handle while Core holds it;
/// [`VideoChild::watch`] waits for the exit on a thread of its own.
pub struct VideoChild {
    /// The process, kept open so its id is not reused while Core holds it.
    handle: Option<OwnedHandle>,
    /// What the watching thread waits on.
    exit: Option<Exit>,
    /// Kept only if neither the thread nor the pool took the wait.
    deferred: Option<ExitWait>,
}

impl std::fmt::Debug for VideoChild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VideoChild")
    }
}

type ExitWait = Box<dyn FnOnce() + Send>;

enum Exit {
    Process(Child),
    /// A helper Core did not start (one that outlived an earlier Core), opened by its id.
    Adopted(OwnedHandle),
    /// A test's stand-in: the "exit code" arrives on the channel.
    Simulated(Receiver<u32>),
}

impl VideoChild {
    fn from_process(child: Child) -> VideoChild {
        let handle = child.as_handle().try_clone_to_owned().ok();
        VideoChild {
            handle,
            exit: Some(Exit::Process(child)),
            deferred: None,
        }
    }

    /// The running helper of process `pid`, which Core did not start: a `facet-video.exe`
    /// Core started handed its arguments to it and ended (exit code
    /// [`snip_ipc::HELPER_FORWARDED_EXIT`]). `None` when it cannot be opened (it has ended).
    pub(crate) fn adopt(pid: u32) -> Option<VideoChild> {
        let handle = snip_win::open_to_wait(pid)?;
        Some(VideoChild {
            handle: None,
            exit: Some(Exit::Adopted(handle)),
            deferred: None,
        })
    }

    /// A helper that is no process, for tests: it "exits" with the code sent on `exit`
    /// (and never, while the sender lives and sends nothing).
    pub fn simulated(exit: Receiver<u32>) -> VideoChild {
        VideoChild {
            handle: None,
            exit: Some(Exit::Simulated(exit)),
            deferred: None,
        }
    }

    /// The exit code once the process has ended, waiting at most `wait`; `None` while it
    /// runs, or for a helper whose handle is not kept here (adopted, or a test's).
    pub(crate) fn ended_within(&self, wait: Duration) -> Option<u32> {
        let h = HANDLE(self.handle.as_ref()?.as_raw_handle());
        let ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: a process handle kept open by `self`; a bounded wait.
        if unsafe { WaitForSingleObject(h, ms) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: as above; `code` is a live local.
        unsafe { GetExitCodeProcess(h, &mut code) }.ok()?;
        Some(code)
    }

    /// Waits for the helper's exit on a thread of its own and calls `on_exit` there with its
    /// exit code. Once per child; a second call does nothing.
    pub(crate) fn watch(&mut self, on_exit: impl FnOnce(u32) + Send + 'static) {
        if self.prepare_watch(on_exit) {
            self.retry_watch();
        }
    }

    fn prepare_watch(&mut self, on_exit: impl FnOnce(u32) + Send + 'static) -> bool {
        let Some(exit) = self.exit.take() else {
            return false;
        };
        self.deferred = Some(Box::new(move || {
            let code = match exit {
                Exit::Process(mut child) => match child.wait() {
                    // An NTSTATUS such as 0xC0000005 comes back as a negative i32.
                    Ok(status) => status.code().map_or(u32::MAX, |c| c as u32),
                    Err(_) => u32::MAX,
                },
                Exit::Adopted(handle) => snip_win::wait_for_exit(&handle),
                Exit::Simulated(rx) => match rx.recv() {
                    Ok(code) => code,
                    // The test dropped its sender: no exit to report.
                    Err(_) => return,
                },
            };
            on_exit(code);
        }));
        true
    }

    /// Transient resource pressure can prevent both submissions. Keep the
    /// real exit and notification together until a worker accepts them.
    pub(crate) fn retry_watch(&mut self) {
        self.try_watch(spawn_exit_wait, queue_exit_wait);
    }

    fn try_watch(
        &mut self,
        thread: impl FnOnce(ExitWait) -> Result<(), ExitWait>,
        pool: impl FnOnce(ExitWait) -> Result<(), ExitWait>,
    ) {
        if let Some(wait) = self.deferred.take() {
            self.deferred = thread(wait).or_else(pool).err();
        }
    }
}

/// Give the thread the process only once it has started. A failed spawn
/// drops its closure, so moving the wait into it would lose the exit.
fn spawn_exit_wait(wait: ExitWait) -> Result<(), ExitWait> {
    let (tx, rx) = mpsc::channel::<ExitWait>();
    let spawned = std::thread::Builder::new()
        .name("snip-video-watch".into())
        .spawn(move || {
            if let Ok(wait) = rx.recv() {
                wait();
            }
        });
    if let Err(e) = spawned {
        warn!("video: cannot start the helper watch thread ({e}), trying the thread pool");
        return Err(wait);
    }
    tx.send(wait).map_err(|e| e.0)
}

fn queue_exit_wait<F: FnOnce() + Send + 'static>(wait: F) -> Result<(), F> {
    use std::ffi::c_void;
    use windows::Win32::System::Threading::{QueueUserWorkItem, WT_EXECUTELONGFUNCTION};

    unsafe extern "system" fn run<F: FnOnce()>(context: *mut c_void) -> u32 {
        // SAFETY: the one callback for a successful submission owns this box.
        let wait = unsafe { Box::from_raw(context.cast::<F>()) };
        // A panic in the notification must not unwind through Windows.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(wait));
        0
    }

    let ptr = Box::into_raw(Box::new(wait));
    // SAFETY: run receives this same pointer once on success. Its closure
    // owns the process and notification and is Send + 'static.
    let queued =
        unsafe { QueueUserWorkItem(Some(run::<F>), Some(ptr.cast()), WT_EXECUTELONGFUNCTION) };
    if let Err(e) = queued {
        warn!("video: cannot watch the helper's exit ({e})");
        // SAFETY: no callback was queued. The box is still ours.
        return Err(*unsafe { Box::from_raw(ptr) });
    }
    Ok(())
}

/// Starts `facet-video.exe <args>` from facet.exe's folder, its handle kept.
pub fn start_video_helper(args: &[&str]) -> Result<VideoChild, WinError> {
    let exe = video_helper_path()
        .filter(|p| p.is_file())
        .ok_or(WinError::new("facet-video: not beside facet.exe", E_FAIL.0))?;
    let child = std::process::Command::new(exe)
        .args(args)
        .env(snip_win::run_log::PARENT, snip_win::run_log::parent())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| {
            WinError::new(
                "facet-video: cannot start it",
                e.raw_os_error().unwrap_or(E_FAIL.0),
            )
        })?;
    Ok(VideoChild::from_process(child))
}

/// What a request's answer is handed to, with the process id of the helper that answered
/// (`None` when none was reached).
type ReplySink = Box<dyn FnOnce(Result<VideoReply, IpcError>, Option<u32>) + Send>;

struct Job {
    pipe: String,
    request: VideoRequest,
    enqueued: Instant,
    ended: Arc<AtomicBool>,
    reply: ReplySink,
    #[cfg(test)]
    already_waited: Duration,
}

/// Requests waiting for the same helper. Its replacement will listen on the
/// same pipe, but must never receive the old Start, Stop or Discard.
#[derive(Default)]
pub(crate) struct VideoRequests {
    ended: Arc<AtomicBool>,
    /// Time already spent waiting for the pipe in a scripted request.
    #[cfg(test)]
    already_waited: Duration,
}

impl VideoRequests {
    pub(crate) fn retire(&mut self) {
        std::mem::take(&mut self.ended).store(true, Ordering::Release);
    }

    pub(crate) fn send(
        &self,
        core_pipe: &str,
        request: VideoRequest,
        reply: impl FnOnce(Result<VideoReply, IpcError>, Option<u32>) + Send + 'static,
    ) {
        enqueue(Job {
            pipe: video_pipe_name(core_pipe),
            request,
            enqueued: Instant::now(),
            ended: Arc::clone(&self.ended),
            reply: Box::new(reply),
            #[cfg(test)]
            already_waited: self.already_waited,
        });
    }
}

/// Decrements a morph-aligned `bar_reveal_delay_ms` by `elapsed_ms` while preserving a
/// non-zero minimum (`1` ms) whenever a morph reveal was originally requested, so a slow
/// helper launch still uses `MorphReveal` (1-frame prime + in-place cross-fade) without
/// pushing reveal past the overlay's hold deadline.
pub(crate) fn adjust_reveal_delay(delay_ms: u32, elapsed_ms: u32) -> u32 {
    if delay_ms == 0 {
        0
    } else {
        delay_ms.saturating_sub(elapsed_ms).max(1)
    }
}

/// Returns `request` with any `Start` job's `bar_reveal_delay_ms` adjusted by `elapsed`
/// spent waiting for the helper's pipe to appear.
fn request_after_wait(request: &VideoRequest, elapsed: Duration) -> VideoRequest {
    match request {
        VideoRequest::Start { job } if job.bar_reveal_delay_ms > 0 => {
            let mut adjusted = job.clone();
            let wait_ms = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
            adjusted.bar_reveal_delay_ms = adjust_reveal_delay(job.bar_reveal_delay_ms, wait_ms);
            VideoRequest::Start { job: adjusted }
        }
        other => other.clone(),
    }
}

/// The one worker that sends to the helper: requests go out in the order they were made
/// (a Stop never overtakes the Start still waiting for the pipe).
static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);

/// Sends `r` to the helper of Core's pipe `core_pipe` on a worker thread, never the caller's,
/// and hands the answer to `reply` there, with the id of the helper's process that was
/// reached. While nobody listens yet, it tries again for up to a second: a helper just
/// started makes its pipe in that time. A `Report` only asks a helper already there.
pub fn send_to_helper(
    core_pipe: &str,
    r: VideoRequest,
    reply: impl FnOnce(Result<VideoReply, IpcError>, Option<u32>) + Send + 'static,
) {
    VideoRequests::default().send(core_pipe, r, reply);
}

fn enqueue(job: Job) {
    let mut worker = WORKER.lock().unwrap_or_else(PoisonError::into_inner);
    let job = match worker.as_ref() {
        Some(tx) => match tx.send(job) {
            Ok(()) => return,
            // The worker ended (it never does, but a panic in a reply could end it).
            Err(mpsc::SendError(job)) => job,
        },
        None => job,
    };
    let (tx, rx) = mpsc::channel::<Job>();
    let spawned = std::thread::Builder::new()
        .name("snip-video-send".into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                deliver(job);
            }
        });
    if spawned.is_err() {
        warn!("video: cannot start the thread that talks to the helper");
        (job.reply)(Err(IpcError::Windows(E_FAIL.0)), None);
        return;
    }
    // The receiver lives in the thread just started.
    if let Err(mpsc::SendError(job)) = tx.send(job) {
        (job.reply)(Err(IpcError::Windows(E_FAIL.0)), None);
        return;
    }
    *worker = Some(tx);
}

/// Sends `r` from this thread to a helper that runs already, and waits for its answer.
pub(crate) fn ask_running_helper(
    core_pipe: &str,
    r: &VideoRequest,
) -> Result<VideoReply, IpcError> {
    let pipe = video_pipe_name(core_pipe);
    send_as::<VideoProtocol>(&pipe, r, send_timeout_ms(r))
}

fn deliver(job: Job) {
    let until = Instant::now() + PIPE_APPEARS;
    #[cfg(test)]
    let until = until - job.already_waited;
    let mut server = None;
    // A clip window opened for Core takes the front: Core hands the helper its right to it,
    // as the command line's forwarding does. With a Stop too (Win+Shift+R is Core's input):
    // the helper opens the clip it stops for review.
    let front = matches!(
        job.request,
        VideoRequest::OpenClip { .. } | VideoRequest::OpenExternalClip { .. } | VideoRequest::Stop
    );
    let mut retry = PIPE_RETRY_INITIAL;
    let ended = || job.ended.load(Ordering::Acquire);
    let result = loop {
        if ended() {
            break Err(IpcError::NoServer);
        }
        let req = request_after_wait(&job.request, job.enqueued.elapsed());
        let sent = send_as_if::<VideoProtocol>(&job.pipe, &req, send_timeout_ms(&req), |pid| {
            // Connecting can wait for a busy pipe. Check again before granting
            // foreground permission or writing to the instance we actually got.
            if ended() {
                return false;
            }
            server = Some(pid);
            if front {
                // SAFETY: plain call; it fails harmlessly when Core holds no such right.
                let _ = unsafe { AllowSetForegroundWindow(pid) };
            }
            true
        });
        match sent {
            Err(IpcError::NoServer) if !matches!(job.request, VideoRequest::Report) => {
                let remaining = until.saturating_duration_since(Instant::now());
                if ended() || remaining.is_zero() {
                    break Err(IpcError::NoServer);
                }
                std::thread::sleep(retry.min(remaining));
                retry = next_pipe_retry(retry);
            }
            other => break other,
        }
    };
    (job.reply)(result, server);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn refusing_a_watch_thread_keeps_the_exit_report_off_the_caller() {
        for started in [false, true] {
            let (tx, rx) = mpsc::channel();
            let caller = std::thread::current().id();
            let (finish, exit) = mpsc::channel();
            let mut child = VideoChild::simulated(exit);
            finish.send(17).unwrap();
            assert!(
                child.prepare_watch(move |code| tx
                    .send((code, std::thread::current().id()))
                    .unwrap())
            );
            child.try_watch(
                |wait| {
                    if !started {
                        return Err(wait);
                    }
                    wait();
                    Ok(())
                },
                queue_exit_wait,
            );
            let (code, reported) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(code, 17);
            assert_eq!(reported == caller, started);
            assert_eq!(
                rx.recv_timeout(Duration::from_secs(10)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
        }
    }

    #[test]
    fn refusing_both_workers_keeps_the_wait_for_the_next_check() {
        let (tx, rx) = mpsc::channel();
        let caller = std::thread::current().id();
        let (finish, exit) = mpsc::channel();
        let mut child = VideoChild::simulated(exit);
        assert!(
            child.prepare_watch(move |code| tx.send((code, std::thread::current().id())).unwrap())
        );
        child.try_watch(Err, Err);
        child.watch(|_| panic!("a second watch must not replace the first"));
        finish.send(0xc0000005).unwrap();
        for _ in 0..2 {
            child.try_watch(Err, Err);
            assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        }
        child.retry_watch();
        child.retry_watch();
        let (code, reported) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(code, 0xc0000005);
        assert_ne!(reported, caller);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    /// Core waits up to its `FINISH_WAIT` for the helper's `Finish` as it quits; the
    /// exchange must not give up before that (it did, at 2 s).
    #[test]
    fn finish_may_take_as_long_as_core_waits_for_it() {
        assert_eq!(
            Duration::from_millis(u64::from(send_timeout_ms(&VideoRequest::Finish))),
            crate::record_flow::FINISH_WAIT
        );
        assert_eq!(send_timeout_ms(&VideoRequest::Stop), SEND_TIMEOUT_MS);
    }

    #[test]
    fn pipe_retry_backoff_starts_fast_and_caps_at_pipe_retry() {
        let mut d = PIPE_RETRY_INITIAL;
        let mut steps = vec![d];
        for _ in 0..5 {
            d = next_pipe_retry(d);
            steps.push(d);
        }
        assert_eq!(
            steps,
            vec![
                Duration::from_millis(2),
                Duration::from_millis(4),
                Duration::from_millis(8),
                Duration::from_millis(16),
                Duration::from_millis(20),
                Duration::from_millis(20),
            ]
        );
    }

    #[test]
    fn the_helper_is_looked_for_beside_this_program_only() {
        let path = video_helper_path().unwrap();
        assert_eq!(path.file_name().unwrap(), VIDEO_HELPER);
        let exe = std::env::current_exe().unwrap();
        assert_eq!(path.parent(), exe.parent());
    }

    #[test]
    fn a_request_nobody_hears_is_answered_with_no_server_after_the_wait() {
        assert_eq!(PIPE_APPEARS, Duration::from_secs(1));
        let requests = VideoRequests {
            already_waited: Duration::from_millis(880),
            ..VideoRequests::default()
        };
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        requests.send(
            &format!(r"\\.\pipe\snip-test-nobody-listens-{}", std::process::id()),
            VideoRequest::Stop,
            move |r, server| {
                let _ = tx.send((r, server, std::thread::current().id()));
            },
        );
        let (r, server, sender) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(r, Err(IpcError::NoServer));
        assert!(server.is_none());
        assert_ne!(sender, std::thread::current().id());
        assert!(requests.already_waited + started.elapsed() >= PIPE_APPEARS);
    }

    #[test]
    fn pipe_wait_subtracts_elapsed_time_from_reveal_delay_and_clamps_to_one() {
        assert_eq!(adjust_reveal_delay(0, 50), 0);
        assert_eq!(adjust_reveal_delay(195, 45), 150);
        assert_eq!(adjust_reveal_delay(195, 195), 1);
        assert_eq!(adjust_reveal_delay(195, 400), 1);

        let job = snip_ipc::RecordJob {
            target: snip_ipc::Target::Zone {
                monitor: snip_ipc::PixelRect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                },
                rect: snip_ipc::PixelRect {
                    left: 100,
                    top: 100,
                    right: 740,
                    bottom: 460,
                },
            },
            fps: 60,
            system_sound: true,
            microphone: false,
            pointer: true,
            countdown: true,
            out_path: PathBuf::from(r"D:\Recordings\clip.mp4"),
            thumbnail_path: PathBuf::from(r"D:\Data\clip.png"),
            review: true,
            from_start_bar: true,
            bar_reveal_delay_ms: 195,
            quiet_game: false,
        };
        let req = VideoRequest::Start { job };
        match request_after_wait(&req, Duration::from_millis(60)) {
            VideoRequest::Start { job } => assert_eq!(job.bar_reveal_delay_ms, 135),
            other => panic!("expected Start, got {other:?}"),
        }
        match request_after_wait(&req, Duration::from_millis(260)) {
            VideoRequest::Start { job } => assert_eq!(job.bar_reveal_delay_ms, 1),
            other => panic!("expected Start, got {other:?}"),
        }
    }
}
