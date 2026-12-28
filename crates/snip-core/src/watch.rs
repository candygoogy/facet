//! Watches the settings file and reports a change 100 ms after the last change notification
//! of its folder, so an editor's several writes give one re-read. What happens to the other
//! files there, such as the writer's own temporary, is not reported.

use std::io::{self, ErrorKind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

/// The quiet time after the last notification before the change is reported.
const SETTLE: Duration = Duration::from_millis(100);

/// The watcher and Core share the last reading. File I/O, parsing and
/// the wait for pending writes all happen outside the lock.
#[derive(Clone)]
pub(crate) struct Seen(Arc<Mutex<LastRead>>);

struct LastRead {
    order: u64,
    write_gen: u64,
    holds: Result<Arc<str>, ErrorKind>,
}

impl Seen {
    /// Once the notification is armed, give Core exactly the bytes the watcher remembers.
    pub(crate) fn at_start(file: &Path) -> (Self, Option<Arc<str>>) {
        let seen = LastRead {
            order: 0,
            write_gen: 0,
            holds: std::fs::read_to_string(file)
                .map(Arc::from)
                .map_err(|e| e.kind()),
        };
        let read = seen.holds.as_ref().ok().cloned();
        (Self(Arc::new(Mutex::new(seen))), read)
    }

    /// Settings asked Core to reload before the folder notification settled.
    /// Only acknowledge bytes Core actually applied. Never hold the window
    /// thread up for the watcher. At worst it parses the same file again.
    pub(crate) fn applied(&self, order: u64, write_gen: u64, text: &Arc<str>) {
        if let Ok(mut last) = self.0.try_lock()
            && order > last.order
        {
            *last = LastRead {
                order,
                write_gen,
                holds: Ok(Arc::clone(text)),
            };
        }
    }

    /// Only skip consecutive identical looks with no intervening Core write. A pipe
    /// request, retry or local choice may have changed the settings already in use.
    pub(crate) fn unchanged(
        &mut self,
        order: u64,
        write_gen: u64,
        read: &io::Result<Arc<str>>,
    ) -> bool {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if last.order.wrapping_add(1) != order || last.write_gen != write_gen {
            return false;
        }
        let same = match (&last.holds, read) {
            (Ok(before), Ok(now)) => before == now,
            (Err(ErrorKind::NotFound), Err(e)) => e.kind() == ErrorKind::NotFound,
            _ => false,
        };
        if same {
            last.order = order;
        }
        same
    }

    /// Commit only the read the reloader returns, never a discarded retry.
    pub(crate) fn remember(&mut self, order: u64, write_gen: u64, read: io::Result<Arc<str>>) {
        let mut last = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // A later pipe request can finish while this reading is in flight.
        if order > last.order {
            *last = LastRead {
                order,
                write_gen,
                holds: read.map_err(|e| e.kind()),
            };
        }
    }
}

/// The watching thread. Dropping it stops the thread.
pub struct SettingsWatcher {
    pub(crate) seen: Seen,
    /// The stop event, as a number so it can cross threads.
    stop: isize,
    /// Set before signalling `stop` so an in-flight callback can abort retries immediately.
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SettingsWatcher {
    /// Starts watching `file`. After 100 ms of quiet in its folder, `on_change` checks
    /// the file after flushing writes. The flag turns true when the watcher is dropped.
    /// Also returns the first reading after registration. None if registration failed.
    pub fn start(
        file: &Path,
        on_change: impl Fn(&AtomicBool, &mut Seen) + Send + 'static,
    ) -> Option<(SettingsWatcher, Option<Arc<str>>)> {
        let name: Vec<u16> = file
            .parent()?
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let change = unsafe {
            FindFirstChangeNotificationW(
                PCWSTR(name.as_ptr()),
                false,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_SIZE,
            )
        }
        .ok()?;
        // SAFETY: no attributes and no name: a private manual-reset event.
        let stop = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
            Ok(e) => e,
            Err(_) => {
                // SAFETY: `change` came from FindFirstChangeNotificationW above.
                let _ = unsafe { FindCloseChangeNotification(change) };
                return None;
            }
        };
        let (change_n, stop_n) = (change.0 as isize, stop.0 as isize);
        let (mut seen, read) = Seen::at_start(file);
        let shared = seen.clone();
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_stopping = Arc::clone(&stopping);
        let spawned = std::thread::Builder::new()
            .name("snip-settings-watch".into())
            .spawn(move || {
                let (change, stop) = (HANDLE(change_n as *mut _), HANDLE(stop_n as *mut _));
                watch(change, stop, &thread_stopping, &mut || {
                    on_change(&thread_stopping, &mut seen);
                });
                // SAFETY: the notification handle is this thread's alone from here.
                let _ = unsafe { FindCloseChangeNotification(change) };
            });
        match spawned {
            Ok(thread) => Some((
                SettingsWatcher {
                    seen: shared,
                    stop: stop_n,
                    stopping,
                    thread: Some(thread),
                },
                read,
            )),
            Err(_) => {
                // SAFETY: both handles came from the calls above; no thread uses them.
                unsafe {
                    let _ = FindCloseChangeNotification(change);
                    let _ = CloseHandle(stop);
                }
                None
            }
        }
    }
}

impl Drop for SettingsWatcher {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        let stop = HANDLE(self.stop as *mut _);
        // SAFETY: the event lives until it is closed below, after the thread has ended.
        let _ = unsafe { SetEvent(stop) };
        if let Some(thread) = self.thread.take() {
            // The event wakes the folder wait. A retry in the callback
            // parks on the thread instead.
            thread.thread().unpark();
            let _ = thread.join();
        }
        // SAFETY: the thread has ended; nothing else holds the event.
        let _ = unsafe { CloseHandle(stop) };
    }
}

/// Wait out a transient file error unless the watcher is closing. A stray
/// wake must not shorten the retry interval.
pub(crate) fn wait_for_retry(stop: &AtomicBool, gap: Duration) {
    let start = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let left = gap.saturating_sub(start.elapsed());
        if left.is_zero() {
            break;
        }
        std::thread::park_timeout(left);
    }
}

/// The watching loop: waits for a change, then for 100 ms without one, then reports.
fn watch(change: HANDLE, stop: HANDLE, stopping: &AtomicBool, on_change: &mut dyn FnMut()) {
    let handles = [stop, change];
    let settle_ms = u32::try_from(SETTLE.as_millis()).unwrap_or(100);
    loop {
        // SAFETY: both handles stay open for this whole loop.
        let first = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if first != WAIT_OBJECT_0.offset(1) {
            return;
        }
        loop {
            // SAFETY: as above; the next notification is armed before waiting.
            if unsafe { FindNextChangeNotification(change) }.is_err() {
                return;
            }
            // SAFETY: as above.
            let next = unsafe { WaitForMultipleObjects(&handles, false, settle_ms) };
            if next == WAIT_TIMEOUT {
                break;
            }
            if next != WAIT_OBJECT_0.offset(1) {
                return;
            }
        }
        if stopping.load(Ordering::Acquire) {
            return;
        }
        on_change();
    }
}

/// `WAIT_OBJECT_0 + n`.
trait Offset {
    fn offset(self, n: u32) -> Self;
}

impl Offset for windows::Win32::Foundation::WAIT_EVENT {
    fn offset(self, n: u32) -> Self {
        windows::Win32::Foundation::WAIT_EVENT(self.0 + n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;

    const A: &str = "[general]\npaused = false\n";
    const B: &str = "[general]\npaused = true\n";

    fn settings_file(tag: &str, text: &str) -> PathBuf {
        let file = std::env::current_exe()
            .unwrap()
            .with_file_name(format!("watch-{tag}-{}.toml", std::process::id()));
        std::fs::write(&file, text).unwrap();
        file
    }

    #[test]
    fn shutdown_wakes_a_watcher_parked_for_a_retry() {
        use std::sync::mpsc;

        let dir = std::env::current_exe()
            .unwrap()
            .with_file_name(format!("watch-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        std::fs::write(&path, A).unwrap();
        let (entered, waiting) = mpsc::channel();
        let (watcher, _) = SettingsWatcher::start(&path, move |stop, _| {
            // The stop may arrive just before park. Its token must last.
            entered.send(()).unwrap();
            wait_for_retry(stop, Duration::from_secs(8));
        })
        .unwrap();
        let thread = watcher.thread.as_ref().unwrap().thread().clone();
        std::fs::write(&path, B).unwrap();
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        let (done, ended) = mpsc::channel();
        let close = std::thread::spawn(move || {
            drop(watcher);
            done.send(()).unwrap();
        });
        let woke = ended.recv_timeout(Duration::from_secs(2)).is_ok();
        // Even a broken implementation must let the test clean up.
        thread.unpark();
        close.join().unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert!(woke, "shutdown waited for the retry instead of waking it");
    }

    #[test]
    fn the_watch_skips_only_the_exact_file_just_applied_by_core() {
        let file = settings_file("applied", A);
        let (mut seen, _) = Seen::at_start(&file);
        std::fs::remove_file(file).unwrap();
        let core = seen.clone();
        let a = Arc::<str>::from(A);
        let b = Arc::<str>::from(B);

        core.applied(1, 0, &b);
        assert!(seen.unchanged(2, 0, &Ok(Arc::clone(&b))));
        assert!(seen.unchanged(3, 0, &Ok(Arc::clone(&b))));
        assert!(!seen.unchanged(4, 0, &Ok(Arc::clone(&a))));
        seen.remember(4, 0, Ok(Arc::clone(&a)));
        assert!(!seen.unchanged(5, 1, &Ok(Arc::clone(&a))), "local write");
        core.applied(6, 1, &b);
        assert!(
            !seen.unchanged(8, 1, &Ok(Arc::clone(&b))),
            "look 7 unconfirmed"
        );

        // A later pipe answer wins against a slow watcher and vice versa.
        core.applied(10, 1, &b);
        seen.remember(9, 1, Ok(Arc::clone(&a)));
        assert!(seen.unchanged(11, 1, &Ok(Arc::clone(&b))));
        seen.remember(13, 1, Ok(Arc::clone(&a)));
        core.applied(12, 1, &b);
        assert!(seen.unchanged(14, 1, &Ok(Arc::clone(&a))));
        assert!(!seen.unchanged(15, 1, &Err(io::Error::from(ErrorKind::NotFound))));

        // With the watcher busy the window thread leaves the work to it.
        let busy = seen.0.lock().unwrap();
        core.applied(16, 1, &b);
        drop(busy);
        assert!(!seen.unchanged(17, 1, &Ok(b)));
    }

    #[test]
    fn a_return_to_the_original_file_after_the_startup_reread_counts() {
        let file = settings_file("startup", A);
        // A first-run page finishes between Core's first read and watch registration.
        std::fs::write(&file, B).unwrap();
        let (mut seen, read) = Seen::at_start(&file);
        assert!(
            snip_settings::read(&read.unwrap())
                .unwrap()
                .settings
                .general
                .paused
        );
        std::fs::write(&file, A).unwrap();
        let changed = !seen.unchanged(1, 0, &std::fs::read_to_string(&file).map(Arc::from));
        std::fs::remove_file(file).unwrap();
        assert!(changed, "Core parsed B but the watcher still remembers A");
    }

    /// Only the settings file's own changes count, each once: not the writer's temporary
    /// beside it, which comes and goes with a write the file does not take.
    #[test]
    fn only_a_change_of_the_file_itself_counts() {
        let dir = std::env::current_exe()
            .expect("test program path")
            .with_file_name("snip-core-watch-seen");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch folder");
        let (file, tmp) = (dir.join("settings.toml"), dir.join("settings.toml.1-0.tmp"));
        std::fs::write(&file, "a").expect("seed");
        let (mut seen, _) = Seen::at_start(&file);
        let mut order = 0;
        let mut changed = || {
            let read = std::fs::read_to_string(&file).map(Arc::from);
            order += 1;
            let different = !seen.unchanged(order, 0, &read);
            if different {
                seen.remember(order, 0, read);
            }
            different
        };
        std::fs::write(&tmp, "ab").expect("temporary");
        assert!(!changed());
        std::fs::rename(&tmp, &file).expect("replaced");
        assert!(changed() && !changed());
        // As long as the old one, and as old: a copy put back does that.
        let written = std::fs::metadata(&file).and_then(|m| m.modified());
        std::fs::write(&tmp, "cd").expect("temporary");
        let opened = std::fs::File::options().write(true).open(&tmp);
        opened
            .and_then(|f| f.set_modified(written?))
            .expect("the old time");
        std::fs::rename(&tmp, &file).expect("replaced");
        assert!(changed() && !changed());
        // One that cannot be read may say anything, and so may the next that can.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file)
            .expect("held");
        assert!(changed() && changed());
        drop(held);
        assert!(changed() && !changed());
        std::fs::remove_file(&file).expect("removed");
        assert!(changed() && !changed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
