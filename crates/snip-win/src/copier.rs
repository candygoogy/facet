//! The copy thread: copies a picture out of memory the graphics card mapped, so the thread
//! that maps it (the UI thread, which owns the immediate context) only maps and unmaps.
//!
//! [`copy_off_thread`] hands a job to one long-lived thread and returns at once; the
//! [`CopyJob`] it gives back tells when the job has ended. Whoever lent the job memory (a
//! mapped staging texture) keeps it alive and mapped until [`CopyJob::try_take`] or
//! [`CopyJob::wait`] says the job is over, or [`CopyJob::stop`] has returned: only then is
//! the job sure to read it no more. [`background_off_thread`] does the same on a second
//! thread, for work that must never hold up a capture's read back.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};

use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};

/// Called on the copy thread once a job has ended, to wake the thread waiting for it.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

type Work = Box<dyn FnOnce() + Send>;

/// A job on the copy thread ([`copy_off_thread`]).
///
/// Dropping it stops the job and waits for it to end, as [`CopyJob::stop`] does.
pub struct CopyJob<T> {
    rx: Receiver<T>,
    shared: Arc<Shared>,
    /// The job has ended (its result was taken, or it gave none).
    over: bool,
}

/// What a job and its [`CopyJob`] both see.
struct Shared {
    /// The job is no longer wanted.
    stop: AtomicBool,
    /// [`QUEUED`], [`RUNNING`] or [`DROPPED`].
    state: AtomicU8,
}

/// The job waits for the copy thread.
const QUEUED: u8 = 0;
/// The copy thread runs it.
const RUNNING: u8 = 1;
/// Dropped before it started: the copy thread skips it.
const DROPPED: u8 = 2;

/// What [`CopyJob::try_take`] finds.
#[derive(Debug, PartialEq, Eq)]
pub enum Taken<T> {
    /// Still running: the memory it reads must stay as it is.
    Running,
    /// Ended with this result.
    Done(T),
    /// Ended without a result (it panicked).
    Lost,
}

/// Runs `job` on the copy thread and returns at once. `job` gets a flag that turns true
/// when the job is no longer wanted ([`CopyJob::stop`]): a long copy looks at it now and
/// then and gives up. `wake`, if any, is called on the copy thread after the job has ended.
/// If the copy thread cannot run, `job` runs here before this returns.
pub fn copy_off_thread<T, F>(job: F, wake: Option<Wake>) -> CopyJob<T>
where
    T: Send + 'static,
    F: FnOnce(&AtomicBool) -> T + Send + 'static,
{
    submit(Lane::Copy, job, wake)
}

/// [`copy_off_thread`] for work no capture waits on (magnetic edges' luma pass): it runs on
/// a second thread at normal priority, so a capture's read back never queues behind it.
pub fn background_off_thread<T, F>(job: F, wake: Option<Wake>) -> CopyJob<T>
where
    T: Send + 'static,
    F: FnOnce(&AtomicBool) -> T + Send + 'static,
{
    submit(Lane::Background, job, wake)
}

/// Which thread a job runs on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lane {
    /// `snip-copy`: read backs on the way to the clipboard, above normal priority.
    Copy,
    /// `snip-copy-bg`: everything else, normal priority.
    Background,
}

fn submit<T, F>(lane: Lane, job: F, wake: Option<Wake>) -> CopyJob<T>
where
    T: Send + 'static,
    F: FnOnce(&AtomicBool) -> T + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(1);
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        state: AtomicU8::new(QUEUED),
    });
    let theirs = Arc::clone(&shared);
    let work: Work = Box::new(move || {
        let start =
            theirs
                .state
                .compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire);
        if start.is_err() {
            // Dropped while it waited: it must not touch what it was lent.
            return;
        }
        let result = catch_unwind(AssertUnwindSafe(|| job(&theirs.stop)));
        if let Ok(result) = result {
            let _ = tx.send(result);
        }
        // `tx` is dropped here at the latest: the job has ended either way.
        drop(tx);
        if let Some(wake) = wake {
            wake();
        }
    });
    let refused = match worker(lane) {
        Some(inbox) => inbox.send(work).err().map(|mpsc::SendError(w)| w),
        None => Some(work),
    };
    if let Some(work) = refused {
        work();
    }
    CopyJob {
        rx,
        shared,
        over: false,
    }
}

impl<T> CopyJob<T> {
    /// The result if the job has ended, without waiting.
    pub fn try_take(&mut self) -> Taken<T> {
        if self.over {
            return Taken::Lost;
        }
        match self.rx.try_recv() {
            Ok(t) => {
                self.over = true;
                Taken::Done(t)
            }
            Err(TryRecvError::Empty) => Taken::Running,
            Err(TryRecvError::Disconnected) => {
                self.over = true;
                Taken::Lost
            }
        }
    }

    /// Waits for the job to end; its result, or `None` if it gave none.
    pub fn wait(mut self) -> Option<T> {
        self.over = true;
        self.rx.recv().ok()
    }

    /// Asks the job to give up and waits for it to end (at most one step of its copy; not
    /// at all when it has not started, which it then never does).
    pub fn stop(self) {
        drop(self);
    }
}

impl<T> Drop for CopyJob<T> {
    fn drop(&mut self) {
        if self.over {
            return;
        }
        self.shared.stop.store(true, Ordering::Release);
        let skipped = self.shared.state.compare_exchange(
            QUEUED,
            DROPPED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        if skipped.is_err() {
            // Running (or done): ends when the job sends its result or drops its sender.
            let _ = self.rx.recv();
        }
    }
}

/// The inbox of `lane`'s thread, started on first use; `None` if it could not start.
fn worker(lane: Lane) -> Option<&'static Sender<Work>> {
    static COPY: OnceLock<Option<Sender<Work>>> = OnceLock::new();
    static BACKGROUND: OnceLock<Option<Sender<Work>>> = OnceLock::new();
    let (cell, name) = match lane {
        Lane::Copy => (&COPY, "snip-copy"),
        Lane::Background => (&BACKGROUND, "snip-copy-bg"),
    };
    cell.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Work>();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                if lane == Lane::Copy {
                    // Its jobs are on the way from a confirm to the clipboard: under load
                    // they should not queue behind normal threads, as the UI thread does
                    // not.
                    // SAFETY: the pseudo-handle of this thread.
                    let _ = unsafe {
                        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL)
                    };
                }
                for work in rx {
                    work();
                }
            })
            .ok()
            .map(|_| tx)
    })
    .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn a_job_runs_off_this_thread_and_wakes() {
        let here = std::thread::current().id();
        let (woke_tx, woke_rx) = channel();
        let woke_tx = std::sync::Mutex::new(woke_tx);
        let wake: Wake = Arc::new(move || {
            let _ = woke_tx.lock().map(|t| t.send(()));
        });
        let job = copy_off_thread(move |_| std::thread::current().id() != here, Some(wake));
        assert!(woke_rx.recv_timeout(Duration::from_secs(5)).is_ok());
        let mut job = job;
        assert_eq!(job.try_take(), Taken::Done(true));
    }

    #[test]
    fn a_read_back_never_waits_behind_background_work() {
        let (release_tx, release_rx) = channel::<()>();
        let (started_tx, started_rx) = channel();
        let long = background_off_thread(
            move |_| {
                let _ = started_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            },
            None,
        );
        assert!(started_rx.recv_timeout(Duration::from_secs(5)).is_ok());
        // The background job still runs: the read back's thread is free all the same.
        let read_back = copy_off_thread(|_| 7, None);
        let (done_tx, done_rx) = channel();
        std::thread::spawn(move || {
            let _ = done_tx.send(read_back.wait());
        });
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)), Ok(Some(7)));
        let _ = release_tx.send(());
        let _ = long.wait();
    }

    #[test]
    fn stop_waits_for_a_job_that_gives_up() {
        let (started_tx, started_rx) = channel();
        let ended = Arc::new(AtomicBool::new(false));
        let ended_in = Arc::clone(&ended);
        let job = copy_off_thread(
            move |stop: &AtomicBool| {
                let _ = started_tx.send(());
                while !stop.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                ended_in.store(true, Ordering::Release);
            },
            None,
        );
        assert!(started_rx.recv_timeout(Duration::from_secs(5)).is_ok());
        job.stop();
        assert!(
            ended.load(Ordering::Acquire),
            "stop returned before the job ended"
        );
    }
}
