//! Fetching a monitor's pointer-free picture off the UI thread.
//!
//! When Desktop Duplication's picture may hold the pointer, [`crate::freeze_quick_with_defer`]
//! can show it at once and hand the next methods (Graphics Capture, then the screen copy) to a
//! worker thread, which puts what they deliver in a [`Slot`]. The worker uses the caller's
//! device: the renderer makes it with its immediate context protected for use from more than
//! one thread (`ID3D11Multithread::SetMultithreadProtected`), so the worker's copies and the
//! UI thread's drawing are serialised by Direct3D. Its textures are the caller's like any
//! other frozen texture.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError, Weak};
use std::time::Instant;

use snip_geometry::Rect;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

use crate::freeze::{Gpu, Screen, Shot, WgcCache, check_parts, clean_shot};
use crate::patch::{CleanFit, PointerAt, pointer_footprints, pointer_parts};
use crate::{CaptureError, Method};

/// Called on the worker thread when a slot is filled.
pub(crate) type Notify = Arc<dyn Fn() + Send + Sync>;

/// A value one thread puts once and another takes, waiting for it or not.
pub(crate) struct Slot<T> {
    state: Mutex<SlotState<T>>,
    filled: Condvar,
}

struct SlotState<T> {
    value: Option<T>,
    /// The value was put (it may have been taken since).
    put: bool,
    notify: Option<Notify>,
    /// What puts the value once a test's [`Slot::wait_take`] begins ([`Slot::on_wait`]).
    #[cfg(any(test, feature = "test-support"))]
    filler: Option<Filler<T>>,
}

/// Fills a slot, called with it.
#[cfg(any(test, feature = "test-support"))]
type Filler<T> = Box<dyn FnOnce(&Slot<T>) + Send>;

impl<T> Slot<T> {
    pub(crate) fn new() -> Arc<Slot<T>> {
        Arc::new(Slot {
            state: Mutex::new(SlotState {
                value: None,
                put: false,
                notify: None,
                #[cfg(any(test, feature = "test-support"))]
                filler: None,
            }),
            filled: Condvar::new(),
        })
    }

    /// Puts `value`, wakes a waiting [`Slot::wait_take`] and calls the notifier, if one is set.
    pub(crate) fn put(&self, value: T) {
        let notify = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            s.value = Some(value);
            s.put = true;
            s.notify.clone()
        };
        self.filled.notify_all();
        if let Some(n) = notify {
            n();
        }
    }

    /// The value, if it has been put and not taken yet. Never waits.
    pub(crate) fn take(&self) -> Option<T> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .value
            .take()
    }

    /// The value, waiting for it until `until`; `None` if it was not put by then.
    pub(crate) fn wait_take(&self, until: Instant) -> Option<T> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let filler = self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .filler
                .take();
            if let Some(fill) = filler {
                fill(self);
            }
        }
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(v) = s.value.take() {
                return Some(v);
            }
            let now = Instant::now();
            if now >= until {
                return None;
            }
            s = self
                .filled
                .wait_timeout(s, until - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Has `fill` put the value as the first [`Slot::wait_take`] begins, on the thread that
    /// waits: a test's value that comes to whoever waits for it, never to one who does not,
    /// however slow the run.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn on_wait(&self, fill: impl FnOnce(&Slot<T>) + Send + 'static) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .filler = Some(Box::new(fill));
    }

    /// Has `notify` called once the value is put: now, if it already was.
    pub(crate) fn on_put(&self, notify: Notify) {
        let already = {
            let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !s.put {
                s.notify = Some(notify.clone());
            }
            s.put
        };
        if already {
            notify();
        }
    }
}

/// The parts of a monitor (its own pixels) to take from its pointer-free picture, the second
/// empty when one is enough; or how that picture is used instead (whole, or not at all).
pub(crate) type CleanParts = Result<[Rect; 2], CleanFit>;

/// Where the worker puts one monitor's pointer-free picture, with the parts of it to take,
/// or why there is none.
pub(crate) type CleanSlot = Slot<Result<(Method, Shot, CleanParts), CaptureError>>;

/// One monitor to capture again, with the methods left to try in order.
pub(crate) struct Job {
    /// The picture kept with the pointer in it, compared with the pointer-free one.
    pub(crate) frozen: ID3D11Texture2D,
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    /// The monitor's `HMONITOR`, as a number so the job can cross threads.
    pub(crate) monitor: isize,
    pub(crate) monitor_name: [u16; 32],
    pub(crate) bounds: Rect,
    pub(crate) hdr: bool,
    /// Windows drew a pointer on this monitor when it was frozen.
    pub(crate) drawn_here: bool,
    /// That pointer, to take only it out; or why it cannot be told.
    pub(crate) pointer: Result<PointerAt, &'static str>,
    pub(crate) methods: Vec<Method>,
    /// Dropped by the frozen screen when nobody wants the picture any more: the job is
    /// skipped if it has not started.
    pub(crate) slot: Weak<CleanSlot>,
}

enum Work {
    Clean(Job),
    /// The monitors changed: the capture items kept for them go.
    Forget,
    /// The renderer changed devices. Drop its old WinRT wrapper on this thread.
    KeepDevice(ID3D11Device),
    #[cfg(test)]
    Inspect(Box<dyn FnOnce(&mut WgcCache) + Send>),
}

static WORKER: OnceLock<Option<Sender<Work>>> = OnceLock::new();

fn worker() -> Option<&'static Sender<Work>> {
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("snip-clean-capture".into())
                .spawn(move || run(rx))
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}

/// Queues `job`; false when the worker cannot take it (its thread could not start).
pub(crate) fn queue(job: Job) -> bool {
    worker().is_some_and(|w| w.send(Work::Clean(job)).is_ok())
}

/// Forgets what the worker keeps per monitor. Call it when the display layout changes.
pub fn forget_monitors() {
    crate::freeze::forget_sdr_white_levels();
    // Only signal an already-started worker; avoid spawning one when nothing is cached yet.
    if let Some(Some(w)) = WORKER.get() {
        let _ = w.send(Work::Forget);
    }
}

/// Queue behind any clean already using the previous device. Never start a
/// worker or wait for a capture to finish during recovery.
pub(crate) fn keep_device(current: &ID3D11Device) {
    if let Some(Some(w)) = WORKER.get() {
        let _ = w.send(Work::KeepDevice(current.clone()));
    }
}

fn run(rx: Receiver<Work>) {
    // SAFETY: plain call on this new thread. Graphics Capture's free-threaded frame pool works
    // in the multithreaded apartment; if this fails, windows-rs falls back to the implicit one.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let mut cache = WgcCache::default();
    for work in rx {
        match work {
            Work::Forget => cache = WgcCache::default(),
            Work::KeepDevice(current) => cache.keep_device(&current),
            #[cfg(test)]
            Work::Inspect(check) => check(&mut cache),
            Work::Clean(job) => {
                let Some(slot) = job.slot.upgrade() else {
                    continue;
                };
                // Not the context's own thread: only copies run on it here.
                let gpu = Gpu {
                    device: &job.device,
                    context: &job.context,
                    owns_context: false,
                };
                let screen = Screen {
                    handle: HMONITOR(job.monitor as *mut core::ffi::c_void),
                    device: job.monitor_name,
                };
                let shot = clean_shot(
                    &gpu,
                    &screen,
                    job.bounds,
                    job.hdr,
                    job.drawn_here,
                    &job.methods,
                    &mut cache,
                );
                // Off the open's path: the pointer's size takes a few system calls, and the
                // comparison of the two pictures a small readback.
                let shot = shot.map(|(method, shot)| {
                    let parts = parts(&job, &gpu, shot.texture());
                    (method, shot, parts)
                });
                slot.put(shot);
            }
        }
    }
}

/// The parts of `job`'s monitor its pointer can cover ([`pointer_parts`]), when `clean`
/// agrees with the frozen picture around them ([`check_parts`]); the whole picture on a
/// monitor in HDR, whose two pictures come through different colour conversions.
fn parts(job: &Job, gpu: &Gpu<'_>, clean: &ID3D11Texture2D) -> CleanParts {
    if job.hdr {
        return Err(CleanFit::Whole("HDR monitor"));
    }
    let pointer = job.pointer.map_err(CleanFit::Whole)?;
    let extent = snip_win::pointer_extent(pointer.handle, job.monitor)
        .ok_or(CleanFit::Whole("pointer size unknown"))?;
    let parts = pointer_parts(&pointer, job.bounds, extent).map_err(CleanFit::Whole)?;
    let hotspot = snip_win::pointer_hotspot(pointer.handle);
    let footprints = pointer_footprints(&pointer, job.bounds, extent, hotspot);
    check_parts(gpu, &job.frozen, clean, parts, footprints)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    #[test]
    fn replacing_the_device_releases_the_workers_wrapper_without_another_capture() {
        use crate::staging::tests::{SERIAL, software_device};
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (old, _) = software_device();
        let (current, _) = software_device();
        let probe = |bind: Option<&ID3D11Device>| {
            let (answer, result) = mpsc::channel();
            let bind = bind.cloned();
            let work = Work::Inspect(Box::new(move |cache| {
                let _ = answer.send(cache.probe_device(bind.as_ref()));
            }));
            worker().unwrap().send(work).unwrap();
            result
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
        };
        // Only wrap two software devices. No monitor, session or frame is needed.
        assert_eq!(probe(Some(&old)).as_ref(), Some(&old));
        crate::release_replaced_device(&current);
        assert!(probe(None).is_none(), "worker still holds the old device");
        // The worker may have bound the new one before Core notices the change.
        assert_eq!(probe(Some(&current)).as_ref(), Some(&current));
        crate::release_replaced_device(&current);
        assert_eq!(probe(None).as_ref(), Some(&current));
        forget_monitors();
        assert!(probe(None).is_none());
    }

    #[test]
    fn a_value_put_later_is_waited_for_and_taken_once() {
        let slot = Slot::<u32>::new();
        let other = Arc::clone(&slot);
        let (waiting, start) = mpsc::channel();
        slot.on_wait(move |_| waiting.send(()).unwrap());
        let putter = std::thread::spawn(move || {
            start.recv().unwrap();
            other.put(7);
        });
        assert_eq!(slot.take(), None);
        let got = slot.wait_take(Instant::now() + Duration::from_secs(5));
        assert_eq!(got, Some(7));
        assert_eq!(slot.take(), None);
        putter.join().unwrap();
    }

    #[test]
    fn a_wait_ends_at_its_deadline_without_a_value() {
        let slot = Slot::<u32>::new();
        let started = Instant::now();
        assert_eq!(slot.wait_take(started + Duration::from_millis(30)), None);
        assert!(started.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn the_notifier_runs_once_whether_set_before_or_after_the_put() {
        let calls = Arc::new(AtomicU32::new(0));
        let count = |calls: &Arc<AtomicU32>| -> Notify {
            let c = Arc::clone(calls);
            Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            })
        };
        let before = Slot::<u32>::new();
        before.on_put(count(&calls));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        before.put(1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let after = Slot::<u32>::new();
        after.put(2);
        after.on_put(count(&calls));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // Taken values still count as put.
        assert_eq!(after.take(), Some(2));
        after.on_put(count(&calls));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
