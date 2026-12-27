//! Threads that start on the first piece of work sent to them and end after [`IDLE`]
//! without one, dropping their recognition engine: the recognition thread
//! ([`crate::submit`]) and the helpers that recognise the bands of a large picture beside
//! it. Nothing is kept while nothing is being read: after a 4K scan the process held 75 MB
//! of private memory, and 7.7 MB once these threads had ended; the first scan took 250 ms
//! and the one after the release 290 ms, both making the threads and engines (warm: about
//! 250 ms; `memory_returns_after_idle` in `tests/all/recognise.rs`, 2026-11-26, provisional).

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::Duration;

use snip_geometry::Bitmap;
use snip_text::Recognised;
use windows::Graphics::Imaging::SoftwareBitmap;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

use crate::OcrError;
use crate::tiles::Tile;

/// How long a thread waits for more work before it ends.
pub(crate) const IDLE: Duration = Duration::from_secs(30);

/// A set of numbered threads, each with its own queue of `T`.
pub(crate) struct Workers<T> {
    /// The queue of each thread that is running, by number.
    queues: Mutex<Vec<Option<Sender<T>>>>,
    /// The threads' name, before their number.
    name: &'static str,
}

impl<T: Send + 'static> Workers<T> {
    /// No thread yet; each starts on its first piece of work.
    pub(crate) const fn new(name: &'static str) -> Self {
        Self {
            queues: Mutex::new(Vec::new()),
            name,
        }
    }

    /// Hands `item` to thread `index`, which runs `handle` on it, starting the thread when
    /// it is not running. Gives `item` back when the thread cannot start.
    pub(crate) fn send(&'static self, index: usize, item: T, handle: fn(T)) -> Result<(), T> {
        let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        if queues.len() <= index {
            queues.resize_with(index + 1, || None);
        }
        let Some(slot) = queues.get_mut(index) else {
            return Err(item);
        };
        // A thread takes its queue out before it ends, under this lock, so a queue found
        // here is read, unless its thread panicked.
        let item = match slot.as_ref() {
            Some(queue) => match queue.send(item) {
                Ok(()) => return Ok(()),
                Err(mpsc::SendError(item)) => item,
            },
            None => item,
        };
        keep_apartment();
        let (queue, rx) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name(format!("{}-{index}", self.name))
            .spawn(move || self.run(index, rx, handle));
        if started.is_err() {
            *slot = None;
            return Err(item);
        }
        // The new thread cannot end before this lock is let go.
        let sent = queue.send(item).map_err(|mpsc::SendError(item)| item);
        *slot = Some(queue);
        sent
    }

    /// Thread `index`: `handle` on each piece of work, until [`IDLE`] passes without one.
    /// Then it takes its queue out and drops its engine.
    fn run(&self, index: usize, rx: Receiver<T>, handle: fn(T)) {
        // SAFETY: plain call on this new thread. The engine is agile, so the multithreaded
        // apartment suits it; if this fails, windows-rs falls back to the implicit one.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        loop {
            match rx.recv_timeout(IDLE) {
                Ok(item) => handle(item),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
                    // Work sent just before the lock was taken is still done.
                    if let Ok(item) = rx.try_recv() {
                        drop(queues);
                        handle(item);
                        continue;
                    }
                    if let Some(slot) = queues.get_mut(index) {
                        *slot = None;
                    }
                    break;
                }
            }
        }
        crate::recognise::release_engine();
        // No `RoUninitialize`: the last one would end the multithreaded apartment and may
        // unload the recogniser's library, while windows-rs keeps its class factories in
        // statics for the process; the next scan then crashed (seen 2026-11-26).
    }
}

/// Keeps the multithreaded apartment for the process, from the first thread started on.
///
/// Without it, the apartment ended with the last of these threads, the recogniser's
/// library could be unloaded, and the next scan crashed on the class factories windows-rs
/// keeps in statics (seen 2026-11-26).
fn keep_apartment() {
    static KEPT: Once = Once::new();
    KEPT.call_once(|| {
        // SAFETY: plain call. Its cookie is never given back, so the apartment lasts as
        // long as the process; if the call fails, the worker threads still join it.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

/// What a helper thread recognises for one [`Task`].
pub(crate) enum TaskWork {
    /// Already prepared with margin; helper returns words in the prepared bitmap's pixels.
    Prepared(SoftwareBitmap),
    /// Shared source bitmap + tile; helper prepares, recognises and strips the margin in parallel.
    Shared {
        bitmap: Arc<Bitmap>,
        tile: Tile,
        max_side: u32,
    },
}

/// A band or tile to recognise and where its words go.
pub(crate) struct Task {
    /// The work for the helper.
    pub(crate) work: TaskWork,
    /// Gets the words.
    pub(crate) reply: Sender<Result<Recognised, OcrError>>,
}

/// The helpers that recognise bands and tiles, each with its own engine.
static HELPERS: Workers<Task> = Workers::new("snip-ocr-band");

/// Hands `task` to helper `index`, starting it when it is not running. Gives the task back
/// when the helper cannot start.
pub(crate) fn send(index: usize, task: Task) -> Result<(), Task> {
    HELPERS.send(index, task, |task| {
        let found = match task.work {
            TaskWork::Prepared(ref bitmap) => crate::recognise::recognise_prepared(bitmap),
            TaskWork::Shared {
                ref bitmap,
                ref tile,
                max_side,
            } => crate::recognise::recognise_tile_for_pool(bitmap, tile, max_side),
        };
        // The asker may have stopped waiting, so a failed send is fine.
        let _ = task.reply.send(found);
    })
}
