//! Watches the settings file's folder and reports a change 100 ms after the last change
//! notification, so an editor's several writes give one re-read.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

/// The quiet time after the last notification before the change is reported.
const SETTLE: Duration = Duration::from_millis(100);

/// The watching thread. Dropping it stops the thread.
pub struct SettingsWatcher {
    /// The stop event, as a number so it can cross threads.
    stop: isize,
    /// Set before signalling `stop` so an in-flight callback can abort retries immediately.
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SettingsWatcher {
    /// Starts watching `folder` (not its subfolders). `on_change` runs on the watching
    /// thread once the folder has been quiet for 100 ms after a change, receiving a flag
    /// that turns `true` as soon as the watcher is being dropped. `None` when the folder
    /// cannot be watched.
    pub fn start(
        folder: &Path,
        on_change: impl Fn(&AtomicBool) + Send + 'static,
    ) -> Option<SettingsWatcher> {
        let name: Vec<u16> = folder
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
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_stopping = Arc::clone(&stopping);
        let spawned = std::thread::Builder::new()
            .name("snip-settings-watch".into())
            .spawn(move || {
                let (change, stop) = (HANDLE(change_n as *mut _), HANDLE(stop_n as *mut _));
                watch(change, stop, &thread_stopping, &on_change);
                // SAFETY: the notification handle is this thread's alone from here.
                let _ = unsafe { FindCloseChangeNotification(change) };
            });
        match spawned {
            Ok(thread) => Some(SettingsWatcher {
                stop: stop_n,
                stopping,
                thread: Some(thread),
            }),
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
            let _ = thread.join();
        }
        // SAFETY: the thread has ended; nothing else holds the event.
        let _ = unsafe { CloseHandle(stop) };
    }
}

/// The watching loop: waits for a change, then for 100 ms without one, then reports.
fn watch(change: HANDLE, stop: HANDLE, stopping: &AtomicBool, on_change: &dyn Fn(&AtomicBool)) {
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
        on_change(stopping);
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
