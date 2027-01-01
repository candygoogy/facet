//! The copy thread: copies a picture out of memory the graphics card mapped, so the thread
//! that maps it (the UI thread, which owns the immediate context) only maps and unmaps.
//!
//! [`copy_off_thread`] hands a job to one long-lived thread and returns at once; the
//! [`CopyJob`] it gives back tells when the job has ended. Whoever lent the job memory (a
//! mapped staging texture) keeps it alive and mapped until [`CopyJob::try_take`] or
//! [`CopyJob::wait`] says the job is over, or [`CopyJob::stop`] has returned: only then is
//! the job sure to read it no more. [`background_off_thread`] does the same on a second
//! thread, for work that must never hold up a capture's read back. [`split`] shares one
//! large copy among the calling thread and a few above-normal helper threads, while
//! [`split_background`] uses a separate bounded below-normal helper pool and defers while a
//! capture [`split`] is active so background compression and QR work never compete with capture
//! read backs or DIB conversion.

use std::cell::{Cell, RefCell};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL,
};

/// Called on the copy thread once a job has ended, to wake the thread waiting for it.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

type Task = Box<dyn FnOnce(&AtomicBool) + Send>;
type Work = Arc<Shared>;

/// A job on the copy thread ([`copy_off_thread`]).
///
/// Dropping it stops the job and waits for it to end, as [`CopyJob::stop`] does.
pub struct CopyJob<T> {
    rx: Receiver<T>,
    // Only the queue or worker owns the job. A lost queue must drop the
    // result sender even when this handle is waiting for it.
    shared: Weak<Shared>,
    /// The job has ended (its result was taken, or it gave none).
    over: bool,
}

/// What a job and its [`CopyJob`] both see.
struct Shared {
    /// The job is no longer wanted.
    stop: AtomicBool,
    /// The worker takes the job to start it. Cancellation takes it instead
    /// if still queued, releasing its buffers without waiting for earlier work.
    queued: Mutex<Option<Task>>,
}

impl Shared {
    fn take(&self) -> Option<Task> {
        self.queued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn run(&self) {
        // Never hold the lock during the copy or its wake callback.
        if let Some(task) = self.take() {
            task(&self.stop);
        }
    }
}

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
    let (work, handle) = queued(job, wake);
    let refused = match worker(lane) {
        Some(inbox) => inbox.send(work).err().map(|mpsc::SendError(w)| w),
        None => Some(work),
    };
    if let Some(work) = refused {
        work.run();
    }
    handle
}

fn queued<T, F>(job: F, wake: Option<Wake>) -> (Work, CopyJob<T>)
where
    T: Send + 'static,
    F: FnOnce(&AtomicBool) -> T + Send + 'static,
{
    let (tx, rx) = mpsc::sync_channel(1);
    let task: Task = Box::new(move |stop| {
        // The crash hook runs before unwinding. It must know that a failed
        // job is handled here (the receiver gets Taken::Lost).
        let result = crate::catch_panic(AssertUnwindSafe(|| job(stop)));
        if let Ok(result) = result {
            let _ = tx.send(result);
        }
        // `tx` is dropped here at the latest: the job has ended either way.
        drop(tx);
        if let Some(wake) = wake {
            wake();
        }
    });
    let work = Arc::new(Shared {
        stop: AtomicBool::new(false),
        queued: Mutex::new(Some(task)),
    });
    let handle = CopyJob {
        rx,
        shared: Arc::downgrade(&work),
        over: false,
    };
    (work, handle)
}

impl<T> CopyJob<T> {
    /// Takes the job's result, leaving a running job in its slot so its mappings stay live.
    pub fn take_from(slot: &mut Option<Self>, wait: bool) -> Option<Taken<T>> {
        let mut job = slot.take()?;
        if wait {
            return Some(job.wait().map_or(Taken::Lost, Taken::Done));
        }
        let result = job.try_take();
        if matches!(result, Taken::Running) {
            *slot = Some(job);
        }
        Some(result)
    }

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
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        shared.stop.store(true, Ordering::Release);
        if shared.take().is_none() {
            // Running (or done): ends when the job sends its result or drops its sender.
            let _ = self.rx.recv();
        }
    }
}

/// Starts the copy thread and [`split`]'s helpers now, at an idle moment, rather than inside
/// the first large copy: a thread's start in a process with the graphics drivers loaded
/// is slow (each loaded DLL is told of it), and on the first whole-screen copy it showed.
/// They then wait for work, at no cost. Call it on any thread; it returns once they are
/// started.
pub fn start_copy_threads() {
    let _ = worker(Lane::Copy);
    let _ = helpers();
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
                    work.run();
                }
            })
            .ok()
            .map(|_| tx)
    })
    .as_ref()
}

/// Helper threads [`split`] and [`split_background`] each run tasks on besides the calling thread.
const HELPERS: usize = 3;
/// Maximum queued [`Split`] notifications per helper inbox. Callers enqueue with non-blocking
/// `try_send` and drain remaining tasks themselves when a helper's queue is full.
const HELPER_QUEUE: usize = 8;
/// Maximum wall-clock time a background job defers to active capture/DIB [`split`] calls before
/// resuming progress unconditionally, preventing starvation under overlapping copies.
const MAX_COPY_WAIT: Duration = Duration::from_millis(60);

/// Number of latency-sensitive [`split`] calls currently in progress.
static COPY_ACTIVE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Re-entrancy depth inside [`split`] on the current thread so nested calls cannot self-block.
    static IN_COPY: Cell<usize> = const { Cell::new(0) };
    /// Shared copy-deferral deadline of the [`split_background`] job currently executing on this
    /// thread, if any.
    static CURRENT_COPY_WAIT: RefCell<Option<Arc<OnceLock<Instant>>>> = const { RefCell::new(None) };
}

fn in_copy() -> bool {
    IN_COPY.try_with(Cell::get).unwrap_or(0) > 0
}

struct CopyActiveGuard;

impl Drop for CopyActiveGuard {
    fn drop(&mut self) {
        let _ = IN_COPY.try_with(|depth| depth.set(depth.get().saturating_sub(1)));
        COPY_ACTIVE.fetch_sub(1, Ordering::Release);
    }
}

struct BgWaitGuard(Option<Arc<OnceLock<Instant>>>);

impl BgWaitGuard {
    fn enter(wait: &Arc<OnceLock<Instant>>) -> Self {
        let prev = CURRENT_COPY_WAIT
            .try_with(|slot| slot.borrow_mut().replace(Arc::clone(wait)))
            .ok()
            .flatten();
        Self(prev)
    }
}

impl Drop for BgWaitGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        let _ = CURRENT_COPY_WAIT.try_with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

/// Parks the calling background thread while any latency-sensitive capture/DIB [`split`] is
/// active, up to the current [`split_background`] job's shared deferral deadline. Costs a single
/// relaxed atomic load when no copy is running and adds zero lock or wakeup overhead to [`split`].
#[inline]
pub fn wait_if_copy_active() {
    if COPY_ACTIVE.load(Ordering::Relaxed) > 0 {
        wait_for_copy_current();
    }
}

/// Defers background work until active capture/DIB [`split`] calls complete or `deadline` expires,
/// without taking a lock or requiring a wakeup on the latency-sensitive copy thread. Also returns
/// immediately if `next` shows all tasks in the job have already been claimed.
#[cold]
fn wait_for_copy_until(deadline: &OnceLock<Instant>, next: Option<&AtomicUsize>, count: usize) {
    if in_copy() {
        return;
    }
    #[cfg(test)]
    let now = tests::copy_time;
    #[cfg(not(test))]
    let now = Instant::now;
    let limit = *deadline.get_or_init(|| now() + MAX_COPY_WAIT);
    while COPY_ACTIVE.load(Ordering::Acquire) > 0 {
        if next.is_some_and(|n| n.load(Ordering::Acquire) >= count) {
            return;
        }
        let Some(remaining) = limit.checked_duration_since(now()) else {
            return;
        };
        if remaining.is_zero() {
            return;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(1)));
    }
}

#[cold]
fn wait_for_copy_current() {
    if in_copy() {
        return;
    }
    let shared = CURRENT_COPY_WAIT
        .try_with(|slot| slot.borrow().clone())
        .ok()
        .flatten();
    if let Some(wait) = shared {
        wait_for_copy_until(&wait, None, 0);
    } else {
        let local = OnceLock::new();
        wait_for_copy_until(&local, None, 0);
    }
}

/// One [`split`] or [`split_background`] call, shared with the helpers it woke.
struct Split {
    /// The next task not taken yet.
    next: AtomicUsize,
    count: usize,
    /// The caller's tasks. Its lifetime is erased: a helper calls it only while counted in
    /// `gate.active`, and the caller returns only once the gate is closed and none is.
    task: *const (dyn Fn(usize) + Sync + 'static),
    /// A task panicked.
    failed: AtomicBool,
    /// Shared deferral deadline on background jobs (`None` on capture [`split`] jobs).
    copy_wait: Option<Arc<OnceLock<Instant>>>,
    gate: Mutex<Gate>,
    left: Condvar,
}

struct Gate {
    /// Helpers inside the tasks now.
    active: usize,
    /// The caller is done: a helper that wakes now runs nothing.
    closed: bool,
}

// SAFETY: `task` is `Sync` and called only under the rules on the field; the rest is
// atomics and a mutex.
unsafe impl Send for Split {}
// SAFETY: as above.
unsafe impl Sync for Split {}

impl Split {
    /// Takes and runs tasks until none is left.
    fn run(&self) {
        let _wait_guard = self.copy_wait.as_ref().map(BgWaitGuard::enter);
        loop {
            if self.next.load(Ordering::Acquire) >= self.count {
                return;
            }
            if let Some(wait) = self.copy_wait.as_deref()
                && COPY_ACTIVE.load(Ordering::Acquire) > 0
            {
                wait_for_copy_until(wait, Some(&self.next), self.count);
                if self.next.load(Ordering::Acquire) >= self.count {
                    return;
                }
            }
            let i = self.next.fetch_add(1, Ordering::AcqRel);
            if i >= self.count {
                return;
            }
            // SAFETY: the caller of `split` is still inside it (see `task`).
            let task = unsafe { &*self.task };
            if crate::catch_panic(AssertUnwindSafe(|| task(i))).is_err() {
                self.failed.store(true, Ordering::Release);
            }
        }
    }

    /// On a helper: runs tasks unless the caller is done already.
    fn help(&self) {
        {
            let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
            if gate.closed {
                return;
            }
            gate.active += 1;
        }
        let _active = ActiveHelper(self);
        self.run();
    }
}

/// Dropping a caught panic payload can itself panic. Even then a helper
/// must leave the count or the caller will wait for it forever.
struct ActiveHelper<'a>(&'a Split);

impl Drop for ActiveHelper<'_> {
    fn drop(&mut self) {
        let job = self.0;
        if std::thread::panicking() {
            job.failed.store(true, Ordering::Release);
        }
        let mut gate = job.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active -= 1;
        if gate.active == 0 {
            job.left.notify_all();
        }
    }
}

/// Close the gate and join the active helpers before the borrowed task
/// goes out of scope, on normal return and on unwind.
struct JoinHelpers<'a>(&'a Split);

impl Drop for JoinHelpers<'_> {
    fn drop(&mut self) {
        let job = self.0;
        let mut gate = job.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.closed = true;
        while gate.active > 0 {
            gate = job.left.wait(gate).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Runs `task(i)` for every `i` in `0..count`, taken in increasing order by this thread and
/// up to [`HELPERS`] helper threads (above normal priority, like the copy thread), and
/// returns once every task has ended. The tasks share the work, so a helper that wakes late
/// leaves its share to the others: never slower than running them all here, give or take a
/// wake. `false` when a task panicked. Splitting a copy of fresh memory over threads
/// divides its page faults among them.
pub fn split(count: usize, task: &(dyn Fn(usize) + Sync)) -> bool {
    let _ = IN_COPY.try_with(|depth| depth.set(depth.get() + 1));
    COPY_ACTIVE.fetch_add(1, Ordering::Acquire);
    let _guard = CopyActiveGuard;
    split_on(helpers(), count, task, None)
}

/// Runs `rows` on each band and its first row index. Returns false if a task panicked.
pub fn split_bands(
    pixels: &mut [u8],
    stride: usize,
    band_rows: usize,
    rows: impl Fn(&mut [u8], usize) + Sync,
) -> bool {
    // Each band is taken by one task only, so the lock is never contended.
    let bands: Vec<_> = pixels
        .chunks_mut(stride * band_rows)
        .map(Mutex::new)
        .collect();
    split(bands.len(), &|i| {
        if let Ok(mut band) = bands[i].lock() {
            rows(&mut band, i * band_rows);
        }
    })
}

/// [`split`] for background CPU work (PNG encoding, QR scanning) that must never occupy the
/// above-normal copy helpers needed by capture read backs and clipboard DIB conversion. Runs
/// on a separate bounded below-normal helper pool and defers starting new tasks while a capture
/// [`split`] is active, up to one shared [`MAX_COPY_WAIT`] deadline per job. If called nested
/// inside an active [`split`], runs inline on the copy thread so it can never deadlock on a
/// background helper waiting for the outer copy to end.
pub fn split_background(count: usize, task: &(dyn Fn(usize) + Sync)) -> bool {
    if count == 0 {
        return true;
    }
    if in_copy() {
        return split_on(&[], count, task, None);
    }
    let copy_wait = Arc::new(OnceLock::new());
    if COPY_ACTIVE.load(Ordering::Acquire) > 0 {
        wait_for_copy_until(&copy_wait, None, 0);
    }
    split_on(background_helpers(), count, task, Some(copy_wait))
}

fn split_on(
    pool: &[SyncSender<Arc<Split>>],
    count: usize,
    task: &(dyn Fn(usize) + Sync),
    copy_wait: Option<Arc<OnceLock<Instant>>>,
) -> bool {
    // SAFETY: only the lifetime is erased; see `Split::task`.
    let task: *const (dyn Fn(usize) + Sync + 'static) = unsafe { std::mem::transmute(task) };
    let shared = Arc::new(Split {
        next: AtomicUsize::new(0),
        count,
        task,
        failed: AtomicBool::new(false),
        copy_wait,
        gate: Mutex::new(Gate {
            active: 0,
            closed: false,
        }),
        left: Condvar::new(),
    });
    let join = JoinHelpers(&shared);
    if count > 1 {
        for helper in pool.iter().take(count - 1) {
            // Non-blocking: if a helper's inbox is already full, the caller (and any free
            // helpers) drains the work instead of queueing unbounded closed jobs.
            let _ = helper.try_send(Arc::clone(&shared));
        }
    }
    shared.run();
    drop(join);
    !shared.failed.load(Ordering::Acquire)
}

/// Starts one bounded pool of [`HELPERS`] worker threads (fewer if the PC has fewer cores,
/// or a thread could not start).
fn spawn_helpers(prefix: &str, above_normal: bool) -> Vec<SyncSender<Arc<Split>>> {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let count = HELPERS.min(cores.saturating_sub(1));
    (0..count)
        .filter_map(|n| {
            let (tx, rx) = mpsc::sync_channel::<Arc<Split>>(HELPER_QUEUE);
            std::thread::Builder::new()
                .name(format!("{prefix}-{n}"))
                .spawn(move || {
                    if above_normal {
                        // Copy helpers only ever run `split` tasks; mark them in-copy so a
                        // nested background check can never self-block.
                        let _ = IN_COPY.try_with(|depth| depth.set(1));
                        // SAFETY: the pseudo-handle of this thread.
                        let _ = unsafe {
                            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL)
                        };
                    } else {
                        // SAFETY: the pseudo-handle of this thread.
                        let _ = unsafe {
                            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL)
                        };
                    }
                    for job in rx {
                        job.help();
                    }
                })
                .ok()
                .map(|_| tx)
        })
        .collect()
}

/// The copy helpers' inboxes. The helpers start on first use.
fn helpers() -> &'static [SyncSender<Arc<Split>>] {
    static HELPERS_INBOXES: OnceLock<Vec<SyncSender<Arc<Split>>>> = OnceLock::new();
    HELPERS_INBOXES.get_or_init(|| spawn_helpers("snip-copy-help", true))
}

/// Separate below-normal helpers for [`split_background`], started lazily on first use.
fn background_helpers() -> &'static [SyncSender<Arc<Split>>] {
    static BG_INBOXES: OnceLock<Vec<SyncSender<Arc<Split>>>> = OnceLock::new();
    BG_INBOXES.get_or_init(|| spawn_helpers("snip-bg-help", false))
}

/// One copy can leave only after the other enters. The last to enter is
/// always inside a split, even if the test thread is descheduled.
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::unwrap_used,
    reason = "a poisoned lock means a test copy thread failed"
)]
pub fn with_overlapping_copies(test: impl FnOnce()) {
    let entered = Mutex::new(Some(0u64));
    let changed = Condvar::new();
    std::thread::scope(|scope| {
        // Wake both producers on success or panic, before the scope joins them.
        struct Stop<'a>(&'a Mutex<Option<u64>>, &'a Condvar);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                *self.0.lock().unwrap() = None;
                self.1.notify_all();
            }
        }
        let _stop = Stop(&entered, &changed);
        for _ in 0..2 {
            scope.spawn(|| {
                while entered.lock().unwrap().is_some() {
                    assert!(split(1, &|_| {
                        let mut n = entered.lock().unwrap();
                        let Some(count) = n.as_mut() else { return };
                        *count += 1;
                        let mine = *count;
                        changed.notify_all();
                        drop(changed.wait_while(n, |v| *v == Some(mine)).unwrap());
                    }));
                }
            });
        }
        let (n, _) = changed
            .wait_timeout_while(entered.lock().unwrap(), Duration::from_secs(2), |v| {
                *v < Some(2)
            })
            .unwrap();
        let ready = *n >= Some(2);
        drop(n);
        assert!(ready, "both copy threads must be inside before the test");
        test();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::catch_unwind;
    use std::sync::atomic::AtomicU8;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn stopping_a_queued_copy_releases_its_pixels_before_the_worker_is_free() {
        let pixels = Arc::new(vec![37u8; 400 * 300 * 4]);
        let weak = Arc::downgrade(&pixels);
        let (sent, received) = channel();
        let wake: Wake = Arc::new(move || {
            let _ = sent.send(());
        });
        let (work, handle) = queued(move |_| pixels, Some(wake));
        // A previous copy is busy. The worker has not taken this job.
        handle.stop();
        assert!(weak.upgrade().is_none());
        work.run();
        assert_eq!(received.try_recv(), Err(TryRecvError::Disconnected));
    }

    #[test]
    fn a_queue_disconnected_before_the_worker_starts_reports_a_lost_copy() {
        let (work, mut handle) = queued(|_| 7, None);
        drop(work);
        assert_eq!(handle.try_take(), Taken::Lost);
    }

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
    fn split_runs_every_task_once_and_returns_after_all() {
        let ran: Vec<AtomicU8> = (0..100).map(|_| AtomicU8::new(0)).collect();
        let threads = Mutex::new(std::collections::HashSet::new());
        let all = split(ran.len(), &|i| {
            // Long enough that the helpers take some.
            std::thread::sleep(Duration::from_micros(200));
            ran[i].fetch_add(1, Ordering::Relaxed);
            let _ = threads
                .lock()
                .map(|mut t| t.insert(std::thread::current().id()));
        });
        assert!(all);
        assert!(ran.iter().all(|r| r.load(Ordering::Relaxed) == 1));
        let used = threads.lock().map(|t| t.len()).unwrap_or(0);
        assert!(used >= 1 && used <= helpers().len() + 1, "{used} threads");
        // A task that panics is told, after every other task has ended.
        let done = AtomicUsize::new(0);
        let all = split(8, &|i| {
            assert!(i != 3, "task 3 fails");
            done.fetch_add(1, Ordering::Relaxed);
        });
        assert!(!all);
        assert_eq!(done.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn the_copy_threads_start_ahead_of_the_first_copy() {
        start_copy_threads();
        // Already running: the first copy and the first split start no thread.
        assert!(worker(Lane::Copy).is_some());
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        assert_eq!(helpers().len(), HELPERS.min(cores - 1));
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

    #[test]
    fn split_never_waits_behind_split_background() {
        let bg_count = background_helpers().len() + 1;
        let state = Arc::new((Mutex::new((0usize, false)), Condvar::new()));
        let background = Arc::clone(&state);
        let bg_handle = std::thread::spawn(move || {
            let ok = split_background(bg_count, &|_| {
                let (lock, changed) = &*background;
                let mut active = lock.lock().unwrap();
                active.0 += 1;
                changed.notify_all();
                drop(
                    changed
                        .wait_while(active, |(_, released)| !*released)
                        .unwrap(),
                );
            });
            assert!(ok);
        });

        // All background helpers and the caller stay occupied during the copy.
        let (lock, changed) = &*state;
        let (active, _) = changed
            .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(5), |(n, _)| {
                *n < bg_count
            })
            .unwrap();
        let occupied = active.0;
        drop(active);

        // Even with every background helper busy, latency-sensitive `split` still gets its
        // own copy helpers immediately.
        let used_threads = Mutex::new(std::collections::HashSet::new());
        let joined = Condvar::new();
        let have_helpers = !helpers().is_empty();
        let ok = occupied == bg_count
            && split(32, &|i| {
                let mut used = used_threads.lock().unwrap();
                if used.insert(std::thread::current().id()) {
                    joined.notify_all();
                }
                // Keep the first task occupied until a second thread arrives.
                // A late helper must still find work, even on a busy machine.
                if i == 0 && have_helpers {
                    drop(
                        joined
                            .wait_timeout_while(used, Duration::from_secs(5), |t| t.len() < 2)
                            .unwrap(),
                    );
                }
            });

        lock.lock().unwrap().1 = true;
        changed.notify_all();
        assert!(bg_handle.join().is_ok());
        assert_eq!(occupied, bg_count);
        assert!(ok);
        if have_helpers {
            let used = used_threads.into_inner().unwrap().len();
            assert!(
                used >= 2,
                "expected copy helpers to stay free while background helpers are busy, got {used}"
            );
        }
    }

    // The task panic is caught, but dropping its payload can still unwind out of run().
    fn fail_during_cleanup(_: usize) {
        struct Payload;
        impl Drop for Payload {
            fn drop(&mut self) {
                panic!("cleanup failed");
            }
        }
        std::panic::panic_any(Payload);
    }

    #[test]
    fn a_late_helper_finds_a_closed_split_after_unwinding() {
        let (tx, rx) = mpsc::sync_channel(1);
        // Keep the queued work inert. Only inspect the gate after the caller unwinds.
        let result = catch_unwind(AssertUnwindSafe(|| {
            split_on(&[tx], 2, &fail_during_cleanup, None)
        }));
        assert!(result.is_err());
        let job = rx.try_recv().unwrap();
        assert!(
            job.gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .closed
        );
    }

    #[test]
    fn an_unwinding_helper_does_not_leave_the_caller_waiting() {
        let job = Split {
            next: AtomicUsize::new(0),
            count: 1,
            task: &fail_during_cleanup,
            failed: AtomicBool::new(false),
            copy_wait: None,
            gate: Mutex::new(Gate {
                active: 0,
                closed: false,
            }),
            left: Condvar::new(),
        };
        let result = catch_unwind(AssertUnwindSafe(|| job.help()));
        assert!(result.is_err());
        let gate = job.gate.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(gate.active, 0);
        assert!(job.failed.load(Ordering::Acquire));
    }

    #[test]
    fn helper_queues_stay_bounded_and_caller_drains_when_full() {
        let (tx, rx) = mpsc::sync_channel::<Arc<Split>>(HELPER_QUEUE);
        let pool = [tx];
        let calls = HELPER_QUEUE * 4;
        for _ in 0..calls {
            let ran = AtomicUsize::new(0);
            let ok = split_on(
                &pool,
                4,
                &|_| {
                    ran.fetch_add(1, Ordering::Relaxed);
                },
                Some(Arc::new(OnceLock::new())),
            );
            assert!(ok);
            assert_eq!(ran.load(Ordering::Relaxed), 4);
        }
        // Only `HELPER_QUEUE` notifications fit in the stalled inbox; the rest were dropped
        // non-blockingly and drained by the caller.
        assert_eq!(rx.try_iter().count(), HELPER_QUEUE);
    }

    thread_local! {
        static COPY_TIMES: RefCell<Option<Receiver<Instant>>> = const { RefCell::new(None) };
    }

    pub(super) fn copy_time() -> Instant {
        COPY_TIMES
            .with_borrow(|clock| clock.as_ref()?.recv().ok())
            .unwrap_or_else(Instant::now)
    }

    #[test]
    fn split_background_defers_new_tasks_while_split_is_active() {
        let copy_entered = Arc::new((Mutex::new(false), Condvar::new()));
        let release_copy = Arc::new((Mutex::new(false), Condvar::new()));
        let bg_started = Arc::new(AtomicUsize::new(0));

        let ce = Arc::clone(&copy_entered);
        let rc = Arc::clone(&release_copy);
        let copy_handle = std::thread::spawn(move || {
            let ok = split(1, &|_| {
                // Re-entrant check on a thread already inside `split` must not self-block.
                wait_if_copy_active();
                {
                    let mut entered = ce.0.lock().unwrap_or_else(PoisonError::into_inner);
                    *entered = true;
                    ce.1.notify_all();
                }
                let mut rel = rc.0.lock().unwrap_or_else(PoisonError::into_inner);
                while !*rel {
                    rel = rc.1.wait(rel).unwrap_or_else(PoisonError::into_inner);
                }
            });
            assert!(ok);
        });

        {
            let mut entered = copy_entered
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            while !*entered {
                entered = copy_entered
                    .1
                    .wait(entered)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }

        let bs = Arc::clone(&bg_started);
        let (tick, times) = mpsc::sync_channel(0);
        let bg_handle = std::thread::spawn(move || {
            COPY_TIMES.set(Some(times));
            let ok = split_background(4, &|_| {
                bs.fetch_add(1, Ordering::Release);
            });
            assert!(ok);
        });

        // A tick for the deadline, then ten waits of one millisecond each.
        // Each send waits for the worker. A stalled test thread cannot let
        // the copy deadline expire, or check before deferral even starts.
        let start = Instant::now();
        let deferred = (0..=11).all(|ms| tick.send(start + Duration::from_millis(ms)).is_ok());
        let early = bg_started.load(Ordering::Acquire);

        {
            let mut rel = release_copy
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *rel = true;
            release_copy.1.notify_all();
        }
        assert!(copy_handle.join().is_ok());
        drop(tick);
        assert!(bg_handle.join().is_ok());
        assert!(deferred, "background work did not defer for the copy");
        assert_eq!(early, 0, "background tasks started during the copy");
        assert_eq!(bg_started.load(Ordering::Acquire), 4);
    }

    #[test]
    fn split_background_completes_under_continuous_copies_and_skips_wait_when_exhausted() {
        with_overlapping_copies(|| {
            // Part A: a background job with mid-task `wait_if_copy_active()` must finish within a
            // bounded timeout even while overlapping copies keep `COPY_ACTIVE > 0` continuously.
            // Start the limit in the worker. A late receiver must still catch a
            // slow job, and starting the thread isn't part of the job.
            const LIMIT: Duration = Duration::from_millis(250);
            let (ready, started) = channel();
            let (done_tx, done_rx) = channel();
            let bg_handle = std::thread::spawn(move || {
                let start = Instant::now();
                ready.send(()).unwrap();
                let ran = AtomicUsize::new(0);
                let ok = split_background(4, &|_| {
                    wait_if_copy_active();
                    ran.fetch_add(1, Ordering::Relaxed);
                });
                let _ = done_tx.send((ok, ran.load(Ordering::Relaxed), start.elapsed()));
            });
            started.recv_timeout(Duration::from_secs(2)).unwrap();
            let result = done_rx.recv_timeout(LIMIT);
            assert!(
                matches!(result, Ok((true, 4, took)) if took <= LIMIT),
                "split_background starved while continuous copies kept COPY_ACTIVE > 0: {result:?}"
            );
            assert!(bg_handle.join().is_ok());

            // Part B: a worker entering `Split::run` after all tasks are already claimed must return
            // immediately without sleeping for `MAX_COPY_WAIT`, even while `COPY_ACTIVE > 0`.
            fn noop(_: usize) {}
            let exhausted = Split {
                next: AtomicUsize::new(4),
                count: 4,
                task: &noop as &(dyn Fn(usize) + Sync + 'static),
                failed: AtomicBool::new(false),
                copy_wait: Some(Arc::new(OnceLock::new())),
                gate: Mutex::new(Gate {
                    active: 0,
                    closed: false,
                }),
                left: Condvar::new(),
            };
            let t0 = Instant::now();
            exhausted.run();
            let exhausted_elapsed = t0.elapsed();
            assert!(
                exhausted.copy_wait.as_ref().unwrap().get().is_none(),
                "an exhausted worker entered the copy wait"
            );
            assert!(
                exhausted_elapsed < MAX_COPY_WAIT / 2,
                "exhausted Split::run slept for {exhausted_elapsed:?} instead of returning immediately"
            );
        });
    }

    #[test]
    fn split_background_nested_inside_split_completes_without_deadlock() {
        // Warm up background helpers so they would immediately enter `help()` if notified.
        assert!(split_background(4, &|_| {}));

        let (done_tx, done_rx) = channel();
        let worker = std::thread::spawn(move || {
            let ran = AtomicUsize::new(0);
            let outer_thread = std::thread::current().id();
            let all_on_outer = AtomicBool::new(true);
            let ok = split(1, &|_| {
                let inner = split_background(4, &|i| {
                    if i == 0 {
                        // Hold task 0 slightly past `MAX_COPY_WAIT` so any erroneously notified
                        // background helper would either deadlock on `COPY_ACTIVE` (if unbounded)
                        // or wake past the cap and claim tasks 1..4 off the copy thread.
                        std::thread::sleep(MAX_COPY_WAIT + Duration::from_millis(15));
                    }
                    if std::thread::current().id() != outer_thread {
                        all_on_outer.store(false, Ordering::Relaxed);
                    }
                    wait_if_copy_active();
                    ran.fetch_add(1, Ordering::Relaxed);
                });
                assert!(inner);
            });
            // A subsequent normal background job must also complete with no wedged helpers.
            let after_ok = split_background(4, &|_| {});
            let _ = done_tx.send((
                ok,
                after_ok,
                ran.load(Ordering::Relaxed),
                all_on_outer.load(Ordering::Relaxed),
            ));
        });

        let received = done_rx.recv_timeout(Duration::from_millis(500));
        assert!(
            received.is_ok(),
            "nested split(1) -> split_background(4) timed out / deadlocked"
        );
        if let Ok((ok, after_ok, ran, all_on_outer)) = received {
            assert!(ok);
            assert!(after_ok);
            assert_eq!(ran, 4);
            assert!(
                all_on_outer,
                "nested split_background must run inline on the copy thread without notifying background helpers"
            );
        }
        assert!(worker.join().is_ok());
    }
}
