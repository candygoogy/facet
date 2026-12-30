//! Windows Share for an unpackaged desktop window. Do all disk and WinRT file
//! work before showing the picker, so there is no outstanding request deferral
//! to complete if the window closes. Nothing here runs until a Share click.

use std::marker::PhantomData;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::ApplicationModel::DataTransfer::{
    DataPackage, DataRequestedEventArgs, DataTransferManager,
};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::RandomAccessStreamReference;
use windows::Storage::{IStorageItem, StorageFile};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::{
    RO_INIT_MULTITHREADED, RO_INIT_SINGLETHREADED, RO_INIT_TYPE, RoInitialize, RoUninitialize,
};
use windows::Win32::UI::Shell::IDataTransferManagerInterop;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::{AgileReference, HSTRING, IInspectable, Interface};

use crate::open_with::{Media, media};
use crate::transfer_file::Snapshot;
use crate::{WinError, lock};

/// Name, tooltip and accessible label for the three surfaces.
pub const LABEL: &str = "Share";
/// Segoe Fluent Icons, Share.
pub const GLYPH: &str = "\u{E72D}";
/// Show immediately, while the worker is preparing the file.
pub const PREPARING: &str = "Preparing to share…";
/// No original or earlier save is substituted on failure.
pub const FAILED: &str = "Couldn’t share this file. Try again in a moment";

struct Apartment(PhantomData<Rc<()>>);

impl Apartment {
    fn enter(kind: RO_INIT_TYPE) -> windows::core::Result<Self> {
        // SAFETY: this guard balances every success on the same thread.
        unsafe { RoInitialize(kind)? };
        Ok(Self(PhantomData))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful RoInitialize. Not Send.
        unsafe { RoUninitialize() };
    }
}

/// A completed temporary file, ready to hand to the UI thread.
pub struct Prepared {
    file: AgileReference<StorageFile>,
    copy: Snapshot,
    kind: Media,
}

impl Prepared {
    /// Run on the preparation worker. A picture has no source path, only
    /// the PNG of the current flattened document.
    pub fn from_snapshot(copy: Snapshot) -> Result<Self, WinError> {
        let kind = media(copy.path()).ok_or_else(|| WinError::failed(FAILED))?;
        let path = copy
            .path()
            .to_str()
            .filter(|_| copy.path().is_absolute())
            .ok_or_else(|| WinError::failed(FAILED))?
            .replace('/', "\\");
        let _apartment =
            Apartment::enter(RO_INIT_MULTITHREADED).map_err(|e| WinError::from_win(FAILED, &e))?;
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_str()))
            .and_then(|op| op.join())
            .map_err(|e| WinError::from_win(FAILED, &e))?;
        let file = AgileReference::new(&file).map_err(|e| WinError::from_win(FAILED, &e))?;
        Ok(Self { file, copy, kind })
    }

    /// The clip player calls this on its worker only after loading,
    /// finalisation and any outstanding save or replacement have succeeded.
    pub fn clip(
        folder: &std::path::Path,
        state: Clip,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, WinError> {
        let Clip::Ready(path) = state else {
            return Err(WinError::failed(FAILED));
        };
        let snapshot =
            Snapshot::clip(folder, &path, cancelled).map_err(|e| WinError::from_io(FAILED, &e))?;
        Self::from_snapshot(snapshot)
    }

    fn supply(
        self,
        data: &DataPackage,
        released: Arc<dyn Fn() + Send + Sync>,
    ) -> windows::core::Result<()> {
        use windows::ApplicationModel::DataTransfer::ShareCompletedEventArgs;
        let title = match self.kind {
            Media::Picture => "Screenshot",
            Media::Clip => "Screen recording",
        };
        data.Properties()?.SetTitle(&HSTRING::from(title))?;
        let file = self.file.resolve()?;
        let item: IStorageItem = file.cast()?;
        // Option<&T> lets the binding infer IIterable<IStorageItem>.
        data.SetStorageItems(Some(&vec![Some(item)].into()), true)?;
        if self.kind == Media::Picture {
            data.SetBitmap(&RandomAccessStreamReference::CreateFromFile(&file)?)?;
        }
        // Keep a read lock as long as Windows keeps the package. A receiver
        // can keep reading even after the source window has been destroyed.
        let lease = Arc::new(Mutex::new(Some(self.copy)));
        let copy = Arc::clone(&lease);
        let done = released.clone();
        data.ShareCompleted(
            &TypedEventHandler::<DataPackage, ShareCompletedEventArgs>::new(move |_, _| {
                accepted(&copy);
                done();
                Ok(())
            }),
        )?;
        let copy = Arc::clone(&lease);
        let cancelled = released.clone();
        data.ShareCanceled(&TypedEventHandler::<DataPackage, IInspectable>::new(
            move |_, _| {
                cancel_supply(&copy);
                cancelled();
                Ok(())
            },
        ))?;
        data.Destroyed(&TypedEventHandler::<DataPackage, IInspectable>::new(
            move |_, _| {
                // In the absence of an explicit cancellation, a target may
                // still be reading. Leave cleanup to the ordinary sweep.
                accepted(&lease);
                lock(&lease).take();
                released();
                Ok(())
            },
        ))?;
        Ok(())
    }
}

fn accepted(lease: &Mutex<Option<Snapshot>>) {
    if let Some(copy) = lock(lease).as_mut() {
        copy.delivered();
    }
}

fn cancel_supply(lease: &Mutex<Option<Snapshot>>) {
    let copy = lock(lease).take();
    drop(copy);
}

/// Clip commands must not accidentally share an old file while saving a trim.
pub enum Clip {
    /// Loading, remuxing, trimming or writing.
    Busy,
    /// The last save or preparation failed.
    Failed,
    /// The complete file represented by the clip window.
    Ready(PathBuf),
}

/// The owner keeps one registration until it closes or starts a new Share.
/// Dropping it also discards an unused file, even if unregistration fails.
pub struct Session {
    manager: DataTransferManager,
    token: i64,
    pending: Arc<Mutex<Option<Prepared>>>,
    _apartment: Apartment,
}

impl Drop for Session {
    fn drop(&mut self) {
        lock(&self.pending).take();
        let _ = self.manager.RemoveDataRequested(self.token);
    }
}

fn deliver<T, E>(
    pending: &Mutex<Option<T>>,
    cancelled: &AtomicBool,
    supply: impl FnOnce(T) -> Result<(), E>,
) -> bool {
    let ready = lock(pending).take();
    // Both opening the picker and filling the package can pump edits.
    // Fail the request before returning to Windows if either was revoked.
    !cancelled.load(Ordering::Acquire)
        && ready.is_some_and(|item| supply(item).is_ok())
        && !cancelled.load(Ordering::Acquire)
}

/// Call on the window thread, with the live editor, preview or clip HWND.
/// Drop any previous session first. The failure callback posts to the
/// window's mailbox and must never retain the window or access it directly.
fn show(
    owner: isize,
    ready: Prepared,
    cancelled: Arc<AtomicBool>,
    failed: impl Fn() + Send + 'static,
    released: Arc<dyn Fn() + Send + Sync>,
) -> Result<Session, WinError> {
    show_inner(HWND(owner as *mut _), ready, cancelled, failed, released)
        .map_err(|e| WinError::from_win(FAILED, &e))
}

fn show_inner(
    hwnd: HWND,
    ready: Prepared,
    cancelled: Arc<AtomicBool>,
    failed: impl Fn() + Send + 'static,
    released: Arc<dyn Fn() + Send + Sync>,
) -> windows::core::Result<Session> {
    // SAFETY: these queries take no pointers to caller data. A stale HWND returns zero.
    if hwnd.is_invalid() || unsafe { GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId() }
    {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
    }
    let apartment = Apartment::enter(RO_INIT_SINGLETHREADED)?;
    let interop = windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>()?;
    // SAFETY: the live top-level owner belongs to this UI thread. The projection
    // passes DataTransferManager's default interface IID and owns the result.
    let manager: DataTransferManager = unsafe { interop.GetForWindow(hwnd)? };
    let pending = Arc::new(Mutex::new(Some(ready)));
    let next = Arc::clone(&pending);
    let revoked = cancelled.clone();
    let token = manager.DataRequested(&TypedEventHandler::<
        DataTransferManager,
        DataRequestedEventArgs,
    >::new(move |_, args| {
        let request = args.ok().and_then(|args| args.Request());
        if let Ok(request) = request {
            if deliver(&next, &revoked, |ready| {
                ready.supply(&request.Data()?, released.clone())
            }) {
                return Ok(());
            }
            let _ = request.FailWithDisplayText(&HSTRING::from(FAILED));
        }
        failed();
        Ok(())
    }))?;
    let session = Session {
        manager,
        token,
        pending,
        _apartment: apartment,
    };
    if cancelled.load(Ordering::Acquire) {
        return Err(windows::Win32::Foundation::E_ABORT.into());
    }
    // SAFETY: the exact HWND used by GetForWindow. On failure Session::drop
    // removes the handler before the apartment is released.
    unsafe { interop.ShowShareUIForWindow(hwnd)? };
    Ok(session)
}

/// A window's optional Share job. Drop on close, replacement or a changed
/// document. The worker never owns the window and never waits on the UI.
pub struct Job {
    replies: std::sync::mpsc::Receiver<Reply>,
    send: std::sync::mpsc::Sender<Reply>,
    wake: Arc<dyn Fn() + Send + Sync>,
    session: Option<Session>,
    finished: bool,
    cancelled: Arc<AtomicBool>,
}

/// Keep in the editor state while a job is current. Dropping this guard
/// cancels delivery even if Windows pumps an edit inside the picker call.
#[must_use]
pub struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

enum Reply {
    Ready(Prepared),
    Released,
    Failed,
}

impl Job {
    /// Start after the click, passing a wake that only posts to the owner.
    /// The closure must use the click's immutable image or finalised clip.
    pub fn start(
        wake: Arc<dyn Fn() + Send + Sync>,
        prepare: impl FnOnce(&dyn Fn() -> bool) -> Result<Prepared, WinError> + Send + 'static,
    ) -> Result<Self, WinError> {
        let (send, replies) = std::sync::mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let done = send.clone();
        let post = wake.clone();
        std::thread::Builder::new()
            .name("facet-share".into())
            .spawn(move || {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                let reply = match crate::catch_panic(std::panic::AssertUnwindSafe(|| {
                    prepare(&|| stop.load(Ordering::Acquire))
                })) {
                    Ok(Ok(ready)) => Reply::Ready(ready),
                    _ => Reply::Failed,
                };
                if !stop.load(Ordering::Acquire) && done.send(reply).is_ok() {
                    post();
                }
            })
            .map_err(|e| WinError::from_io(FAILED, &e))?;
        Ok(Self {
            replies,
            send,
            wake,
            session: None,
            finished: false,
            cancelled,
        })
    }

    /// Cancel from a nested window message without touching the UI job
    /// or unregistering a Windows handler while it is running.
    pub fn cancel_on_drop(&self) -> CancelOnDrop {
        CancelOnDrop(self.cancelled.clone())
    }

    /// A fresh click may replace an abandoned picker,
    /// until DataRequested takes the package for a receiver.
    pub fn can_restart(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| lock(&s.pending).is_some())
    }

    /// A target accepted the data, Windows cancelled, or the package was released.
    pub fn finished(&self) -> bool {
        self.finished
    }

    /// Called by the owner's wake handler. True once, when Windows opens.
    /// On error drop the job and show FAILED using the owner's usual toast.
    pub fn poll(&mut self, owner: isize) -> Result<bool, WinError> {
        let Ok(reply) = self.replies.try_recv() else {
            return Ok(false);
        };
        if matches!(reply, Reply::Released) {
            self.finished = true;
            return Ok(false);
        }
        let Reply::Ready(ready) = reply else {
            return Err(WinError::failed(FAILED));
        };
        let failed = self.send.clone();
        let wake = self.wake.clone();
        let ended = self.send.clone();
        let post = self.wake.clone();
        let released = Arc::new(move || {
            if ended.send(Reply::Released).is_ok() {
                post();
            }
        });
        self.session = Some(show(
            owner,
            ready,
            self.cancelled.clone(),
            move || {
                if failed.send(Reply::Failed).is_ok() {
                    wake();
                }
            },
            released,
        )?);
        Ok(true)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn windows_review_cancellation_releases_the_copy_before_destruction() -> std::io::Result<()> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("share-lease-{}", std::process::id()));
        for sent in [false, true] {
            let copy = Snapshot::picture(
                &dir,
                "Test.png",
                b"\x89PNG\r\n\x1a\n\0\0\0\0IEND\xaeB\x60\x82",
            )?;
            let path = copy.path().to_owned();
            let lease = Mutex::new(Some(copy));
            if sent {
                accepted(&lease);
            }
            cancel_supply(&lease);
            assert_eq!(path.try_exists()?, sent);
            if sent {
                std::fs::remove_file(path)?;
            }
        }
        std::fs::remove_dir(dir)?;
        Ok(())
    }

    #[test]
    fn one_click_supplies_only_its_snapshot_even_on_reentry_or_failure() {
        let cancelled = AtomicBool::new(false);
        let pending = Mutex::new(Some("edited"));
        assert!(!deliver(&pending, &cancelled, |item| {
            assert_eq!(item, "edited");
            assert!(!deliver(&pending, &cancelled, |_| Ok::<_, ()>(())));
            Err(())
        }));
        assert!(!deliver(&pending, &cancelled, |_| Ok::<_, ()>(())));
        let pending = Mutex::new(Some("clip"));
        assert!(deliver(&pending, &cancelled, |item| if item == "clip" {
            Ok(())
        } else {
            Err(())
        }));
        assert!(!deliver(&pending, &cancelled, |_| Ok::<_, ()>(())));
    }

    #[test]
    fn an_edit_during_picker_dispatch_revokes_the_pending_picture() {
        let pending = Mutex::new(Some("before redaction"));
        let cancelled = Arc::new(AtomicBool::new(false));
        drop(CancelOnDrop(cancelled.clone()));
        assert!(!deliver(&pending, &cancelled, |_| -> Result<(), ()> {
            unreachable!("revoked picture reached receiver")
        }));
        assert!(lock(&pending).is_none());
        let pending = Mutex::new(Some("edited while filling the package"));
        let cancelled = AtomicBool::new(false);
        assert!(!deliver(&pending, &cancelled, |_| {
            cancelled.store(true, Ordering::Release);
            Ok::<_, ()>(())
        }));
    }

    #[test]
    fn busy_and_failed_clips_never_reach_windows() {
        for state in [Clip::Busy, Clip::Failed] {
            assert!(Prepared::clip(Path::new("unused"), state, &|| false).is_err());
        }
    }

    #[test]
    fn closing_during_preparation_discards_the_reply_and_the_wake() -> Result<(), WinError> {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let (wake, wakes) = channel();
        let (enter, entered) = channel();
        let (send, go) = channel();
        let wait = Duration::from_secs(5);
        let job = Job::start(
            Arc::new(move || {
                let _ = wake.send(());
            }),
            move |_| {
                let _ = enter.send(());
                let _ = go.recv_timeout(wait);
                Err(WinError::failed(FAILED))
            },
        )?;
        assert!(entered.recv_timeout(wait).is_ok());
        drop(job);
        assert!(send.send(()).is_ok());
        assert_eq!(
            wakes.recv_timeout(wait),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        Ok(())
    }

    #[test]
    fn a_package_release_completes_the_click_without_opening_a_second_picker()
    -> Result<(), WinError> {
        let (resume, wait) = std::sync::mpsc::channel::<()>();
        let mut job = Job::start(
            Arc::new(|| panic!("closed worker woke the window")),
            move |_| {
                let _ = wait.recv_timeout(std::time::Duration::from_secs(5));
                Err(WinError::failed(FAILED))
            },
        )?;
        assert!(!job.finished());
        assert!(!job.poll(0)?);
        assert!(job.send.send(Reply::Released).is_ok());
        assert!(!job.poll(0)?);
        assert!(job.finished());
        drop(job);
        drop(resume);
        Ok(())
    }

    #[test]
    fn worker_failure_is_reported_once_without_showing_anything() -> Result<(), WinError> {
        let (wake, wakes) = std::sync::mpsc::channel();
        let mut job = Job::start(
            Arc::new(move || {
                let _ = wake.send(());
            }),
            |_| Err(WinError::failed(FAILED)),
        )?;
        assert!(
            wakes
                .recv_timeout(std::time::Duration::from_secs(5))
                .is_ok()
        );
        assert!(job.poll(0).is_err());
        assert!(!job.poll(0)?);
        Ok(())
    }
}
