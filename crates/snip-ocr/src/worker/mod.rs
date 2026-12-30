//! Run the models in a second copy of this executable. RTen may abort the
//! process on allocation failure and its global thread pool never shuts down.
//! The parent keeps the original bitmap for Windows in either case.

mod wire;

use std::io::{self, BufReader, BufWriter};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::{Duration, Instant};

use snip_geometry::Bitmap;
use snip_text::Recognised;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::model::{self, Engine};

const SWITCH: &str = "--text-worker";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TIMEOUT: Duration = Duration::from_secs(5);

static ENABLED: AtomicBool = AtomicBool::new(false);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// Call once on startup, with the arguments after the program name, before
/// single-instance handling, logging or crash recovery. A private worker
/// launch returns its exit status here. Other launches merely register that
/// the executable understands the worker switch. No model or thread starts.
pub fn worker_main(args: &[String]) -> Option<ExitCode> {
    if args == [SWITCH] {
        return Some(if serve().is_some() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    ENABLED.store(true, Ordering::Relaxed);
    None
}

/// Only overlap a picture that has arrived. A worker started ahead of a
/// selection must finish checking its models even if no picture ever comes.
/// If the pipe cannot be queried, read normally after both models load.
fn picture_waiting(input: &impl std::os::windows::io::AsHandle) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Pipes::PeekNamedPipe;

    let pipe = HANDLE(input.as_handle().as_raw_handle());
    let mut available = 0;
    // SAFETY: the reader owns the live handle. Ask only for a byte count,
    // before the first read, with no other thread reading from this pipe.
    unsafe { PeekNamedPipe(pipe, None, 0, None, Some(&mut available), None) }.is_ok()
        && available != 0
}

fn serve() -> Option<()> {
    let path = std::env::current_exe().ok()?;
    let mut input = io::stdin().lock();
    let mut tried_first = false;
    let (engine, first) = Engine::start(path.parent()?, || {
        tried_first = picture_waiting(&input);
        if tried_first {
            wire::receive_picture(&mut input).ok()
        } else {
            None
        }
    })?;
    let mut out = BufWriter::new(io::stdout().lock());
    if let Some((id, words)) = first {
        wire::send_words(&mut out, id, &words).ok()?;
    } else if tried_first {
        // A malformed or incomplete first request ends the stream.
        return Some(());
    }
    while let Ok((id, picture)) = wire::receive_picture(&mut input) {
        let words = engine.recognise(&picture).unwrap_or_default();
        wire::send_words(&mut out, id, &words).ok()?;
    }
    Some(())
}

fn memory_available() -> bool {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the size field describes the writable local structure.
    unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok()
        && status.ullAvailPhys.min(status.ullAvailPageFile) >= 512 * 1024 * 1024
}

pub(super) fn wanted(owner: Option<&Weak<()>>) -> bool {
    owner.is_none_or(|o| o.strong_count() != 0)
}

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// No Idle signal until a real scan finishes. An abandoned drag therefore
/// loses its speculative child after TIMEOUT, even if no scan ever arrives.
pub(super) fn prepare() {
    if let Ok(mut slot) = SESSION.try_lock() {
        *slot = Session::acquire(slot.take(), None);
    }
}

/// None selects the existing Windows path, including any failure to spawn,
/// authenticate, run, or get a complete valid response. Never queue another
/// picture behind a busy worker (the app already serialises scans).
pub(super) fn read(b: &Bitmap, interest: Option<&Weak<()>>) -> Option<Recognised> {
    if !model::eligible(b.size)
        || !enabled()
        || !wanted(interest)
        || !crate::recognise::valid_pixels(b)
    {
        return None;
    }
    let mut slot = SESSION.try_lock().ok()?;
    let session = Session::acquire(slot.take(), interest)?;
    let pipes = session.pipes.upgrade()?;
    let mut io = pipes.try_lock().ok()?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    wire::send_picture(&mut io.input, id, b).ok()?;
    let words = wire::receive_words(&mut io.output, id, b.size).ok()?;
    if session.control.send(Signal::Idle).is_ok() {
        *slot = Some(session);
    }
    (!words.is_empty()).then_some(words)
}

struct Session {
    // The watcher owns the pipes between reads. An idle or abandoned
    // worker must release both handles and the read buffer with the child.
    pipes: Weak<Mutex<Pipes>>,
    control: mpsc::SyncSender<Signal>,
}

/// Own the worker from the moment it starts, including while its watcher
/// is being started. A failed launch drops the closure without running it.
/// Closing stdin alone cannot stop a child stuck loading the models.
struct WorkerProcess(Child);

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Pipes {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

enum Signal {
    Start(Option<Weak<()>>),
    Idle,
}

impl Session {
    fn signals() -> (mpsc::SyncSender<Signal>, mpsc::Receiver<Signal>) {
        // A Start must reach the watcher. Queuing it between a timeout and
        // the receiver's drop would send a picture to a retiring worker.
        mpsc::sync_channel(0)
    }

    fn acquire(previous: Option<Self>, interest: Option<&Weak<()>>) -> Option<Self> {
        if !memory_available() {
            return None;
        }
        match previous {
            Some(s) if s.control.send(Signal::Start(interest.cloned())).is_ok() => Some(s),
            _ => Self::start(interest.cloned()),
        }
    }

    fn command() -> io::Result<Command> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg(SWITCH)
            // RTen writes these diagnostics to stdout, our binary reply pipe.
            .env_remove("RTEN_TIMING")
            .env_remove("RTEN_OPTIMIZER_DEBUG")
            .env_remove("RTEN_INFER_SHAPES_DEBUG")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        Ok(command)
    }

    fn start(interest: Option<Weak<()>>) -> Option<Self> {
        let child = Self::command().ok()?.spawn().ok()?;
        let mut child = WorkerProcess(child);
        let input = child.0.stdin.take()?;
        let output = BufReader::new(child.0.stdout.take()?);
        let (control, rx) = Self::signals();
        let pipes = Arc::new(Mutex::new(Pipes { input, output }));
        let session = Self {
            pipes: Arc::downgrade(&pipes),
            control,
        };
        std::thread::Builder::new()
            .name("snip-ocr-watch".into())
            .spawn(move || supervise(child, rx, interest, pipes))
            .ok()?;
        Some(session)
    }
}

/// Killing only our own child closes its pipe ends and unblocks even a
/// stalled write. The watcher owns the process handle and reaps it on exit.
fn supervise(
    child: WorkerProcess,
    rx: mpsc::Receiver<Signal>,
    interest: Option<Weak<()>>,
    pipes: Arc<Mutex<Pipes>>,
) {
    let mut busy = Some((Instant::now(), interest));
    loop {
        let wait = if let Some((since, owner)) = &busy {
            if !wanted(owner.as_ref()) || since.elapsed() >= TIMEOUT {
                break;
            }
            if owner.is_some() {
                Duration::from_millis(12)
            } else {
                TIMEOUT
            }
        } else {
            crate::pool::IDLE
        };
        match rx.recv_timeout(wait) {
            Ok(Signal::Idle) => busy = None,
            Ok(Signal::Start(owner)) => busy = Some((Instant::now(), owner)),
            Err(mpsc::RecvTimeoutError::Timeout) if busy.is_some() => continue,
            Err(_) => break,
        }
    }
    drop(rx);
    // Close an idle worker's input before reaping it. An in-flight
    // request still owns the pipes until the child exits and unblocks it.
    drop(pipes);
    drop(child);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsHandle;

    #[test]
    fn a_timed_out_watch_cannot_accept_a_new_scan_in_its_inbox() {
        let (control, rx) = Session::signals();
        assert!(matches!(
            rx.recv_timeout(Duration::ZERO),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert!(matches!(
            control.try_send(Signal::Start(None)),
            Err(mpsc::TrySendError::Full(_))
        ));
        drop(rx);
        assert!(control.send(Signal::Start(None)).is_err());
    }

    #[test]
    fn the_worker_reserves_stdout_for_replies() {
        let command = Session::command().unwrap();
        for key in [
            "RTEN_TIMING",
            "RTEN_OPTIMIZER_DEBUG",
            "RTEN_INFER_SHAPES_DEBUG",
        ] {
            assert!(
                command.get_envs().any(|(k, v)| k == key && v.is_none()),
                "{key}"
            );
        }
    }

    #[test]
    fn checking_for_a_waiting_picture_leaves_its_request_id_in_the_pipe() -> io::Result<()> {
        use std::io::{Read, Write};

        let (mut input, mut sender) = io::pipe()?;
        assert!(!picture_waiting(&input));
        let id = 73u64.to_le_bytes();
        sender.write_all(&id)?;
        assert!(picture_waiting(&input));
        drop(sender);
        let mut read = [0; 8];
        input.read_exact(&mut read)?;
        assert_eq!(read, id);
        assert!(!picture_waiting(&input));
        Ok(())
    }

    #[test]
    fn dropping_the_unstarted_watch_closes_its_worker() {
        const CHILD: &str = "SNIP_TEST_OCR_WAIT_PIPE";
        let exe = std::env::current_exe().unwrap();
        if std::env::var_os(CHILD).as_deref() == Some(exe.as_os_str()) {
            // Only the child of this test has this pipe. The parent holds
            // the other end until after it checks the worker's exit.
            let _ = io::Read::read_exact(&mut io::stdin().lock(), &mut [0]);
            return;
        }

        let mut child = Command::new(&exe)
            .args([
                "--exact",
                "worker::tests::dropping_the_unstarted_watch_closes_its_worker",
            ])
            .env(CHILD, &exe)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pipe = child.stdin.take().unwrap();
        let id = child.id();
        let keep_id = child.as_handle().try_clone_to_owned().unwrap();
        assert_eq!(snip_win::liveness(id), snip_win::Liveness::Running);
        // A failed watcher launch drops its closure without running it.
        let worker = WorkerProcess(child);
        let watch = move || drop(worker);
        drop(watch);
        assert_eq!(snip_win::liveness(id), snip_win::Liveness::Ended);
        drop((pipe, keep_id));
    }
}
