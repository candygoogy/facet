//! The clipboard.
//!
//! Every write goes through one owner window on its own thread with a message loop (the
//! thread `snip-clipboard`, started by the first copy). A copied picture is placed as
//! CF_DIBV5 (32-bit, straight alpha, sRGB) at once; "PNG" is announced with delayed rendering,
//! encoded on a background thread, and handed over when a program asks for it
//! (`WM_RENDERFORMAT`). [`flush_clipboard`] renders what is still delayed and ends the
//! thread, so the picture stays pasteable after snip exits.

use std::cell::Cell;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use snip_geometry::{Bitmap, Size};
use snip_win::WinError;
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, ERROR_CLASS_ALREADY_EXISTS, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM,
    LRESULT, SetLastError, WIN32_ERROR, WPARAM,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_DESTROYCLIPBOARD, WM_RENDERALLFORMATS,
    WM_RENDERFORMAT, WNDCLASSW,
};
use windows::core::w;

use crate::encode::{decode_png, encode_png_fast, is_valid, premultiply, unpremultiply};

/// Why a copy failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClipError {
    /// Another program kept the clipboard open through every retry.
    #[error("the clipboard is held by another program")]
    Busy,
    /// A Windows call failed.
    #[error(transparent)]
    Win(#[from] WinError),
}

/// Retries after the first attempt to open a busy clipboard.
const OPEN_RETRIES: u32 = 5;
/// The wait between two attempts.
const RETRY_GAP: Duration = Duration::from_millis(20);
/// How long a copy waits for the owner thread. Far above a normal copy, which takes
/// milliseconds; reached only if the owner thread is stuck.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// Posted to the owner window: requests are waiting in its channel.
const WM_SNIP_REQUEST: u32 = WM_APP + 1;

/// Puts `b` on the clipboard, replacing what was there: CF_DIBV5 at once, PNG on request.
///
/// Returns once the bitmap is placed; the PNG is encoded in the background. A busy clipboard
/// is retried 5 times, 20 ms apart, then [`ClipError::Busy`] is returned.
pub fn copy_image(b: Arc<Bitmap>) -> Result<(), ClipError> {
    send(Content::Image(b))
}

/// [`copy_image`] without waiting: hands `b` to the clipboard's thread and returns at once.
/// `done` gets the result as [`copy_image`] would return it, exactly once, on the clipboard's
/// thread right after the bitmap is placed (or on this thread if `b` cannot be handed over).
/// Copies are placed in the order they were asked for.
pub fn copy_image_then(b: Arc<Bitmap>, done: impl FnOnce(Result<(), ClipError>) + Send + 'static) {
    hand_over(Content::Image(b), Reply(Some(Box::new(done))));
}

/// Puts `s` on the clipboard as Unicode text, replacing what was there. Retries as
/// [`copy_image`] does.
pub fn copy_text(s: &str) -> Result<(), ClipError> {
    send(Content::Text(s.to_owned()))
}

/// Puts `paths` on the clipboard as files, replacing what was there: CF_HDROP plus
/// "Preferred DropEffect" set to copy, so a paste in Explorer or a chat app copies the files.
/// Retries as [`copy_image`] does. `paths` must not be empty.
pub fn copy_files(paths: &[PathBuf]) -> Result<(), ClipError> {
    if paths.is_empty() {
        return Err(WinError::new("copy_files: no paths", E_INVALIDARG.0).into());
    }
    send(Content::Files(paths.to_vec()))
}

/// Renders every format still delayed, then closes the owner window and ends its thread.
///
/// Core calls this once on exit, before the process ends: without it the PNG form is lost
/// (the bitmap stays). Blocks until a pending PNG is encoded and placed. A later copy starts
/// a new owner thread.
pub fn flush_clipboard() {
    let owner = lock(&OWNER).take();
    if let Some(owner) = owner {
        // WM_CLOSE destroys the window; Windows sends WM_RENDERALLFORMATS before it goes.
        if post(owner.hwnd, WM_CLOSE).is_ok() {
            let _ = owner.thread.join();
        }
    }
}

/// The picture on the clipboard as a premultiplied bitmap, for tests.
///
/// Reads both the PNG and the CF_DIBV5 form when present (asking for the PNG triggers delayed
/// rendering). `None` if the clipboard cannot be opened, holds no picture, or the two forms
/// differ.
pub fn read_image() -> Option<Bitmap> {
    let _open = open_clipboard(None).ok()?;
    let png = clipboard_bytes(png_format()).and_then(|b| decode_png(&b));
    let dib = clipboard_bytes(u32::from(CF_DIBV5.0)).and_then(|b| decode_dib(&b));
    match (png, dib) {
        (Some(png), Some(dib)) => (png == dib).then_some(png),
        (png, dib) => png.or(dib),
    }
}

/// The Unicode text on the clipboard, up to its terminating zero, for tests. `None` if the
/// clipboard cannot be opened or holds no text.
pub fn read_text() -> Option<String> {
    let _open = open_clipboard(None).ok()?;
    let bytes = clipboard_bytes(u32::from(CF_UNICODETEXT.0))?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|u| *u != 0)
        .collect();
    String::from_utf16(&units).ok()
}

/// The files on the clipboard (CF_HDROP) and the "Preferred DropEffect" next to them, for
/// tests. `None` if the clipboard cannot be opened or holds no files.
pub fn read_files() -> Option<(Vec<PathBuf>, Option<u32>)> {
    let _open = open_clipboard(None).ok()?;
    let bytes = clipboard_bytes(u32::from(CF_HDROP.0))?;
    let paths = parse_drop_files(&bytes)?;
    let effect = clipboard_bytes(drop_effect_format())
        .and_then(|b| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)));
    Some((paths, effect))
}

/// The DROPFILES block for `paths`: a 20-byte header (offset to the list, point, non-client
/// flag, wide flag) and the paths as UTF-16, each ended by a zero, the list by one more.
fn drop_files_block(paths: &[PathBuf]) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    let mut block = Vec::new();
    block.extend_from_slice(&20u32.to_le_bytes()); // pFiles
    block.extend_from_slice(&[0; 12]); // pt.x, pt.y, fNC
    block.extend_from_slice(&1u32.to_le_bytes()); // fWide
    for path in paths {
        for unit in path.as_os_str().encode_wide().chain([0]) {
            block.extend_from_slice(&unit.to_le_bytes());
        }
    }
    block.extend_from_slice(&0u16.to_le_bytes());
    block
}

/// The paths in a DROPFILES block of wide characters.
fn parse_drop_files(block: &[u8]) -> Option<Vec<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    let offset = usize::try_from(u32::from_le_bytes(block.get(..4)?.try_into().ok()?)).ok()?;
    let wide = u32::from_le_bytes(block.get(16..20)?.try_into().ok()?);
    if wide == 0 {
        return None;
    }
    let units: Vec<u16> = block
        .get(offset..)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let paths: Vec<PathBuf> = units
        .split(|u| *u == 0)
        .take_while(|name| !name.is_empty())
        .map(|name| PathBuf::from(std::ffi::OsString::from_wide(name)))
        .collect();
    (!paths.is_empty()).then_some(paths)
}

/// The clipboard format id of "Preferred DropEffect".
fn drop_effect_format() -> u32 {
    // SAFETY: a static NUL-terminated name; registering an existing name returns its id.
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

// ---------- The owner thread ----------

/// What a copy puts on the clipboard.
enum Content {
    Image(Arc<Bitmap>),
    Text(String),
    Files(Vec<PathBuf>),
}

/// A copy waiting for the owner thread, and where its answer goes.
struct Request {
    content: Content,
    answer: Reply,
}

/// What a copy's result is handed to.
type Answer = Box<dyn FnOnce(Result<(), ClipError>) + Send>;

/// Where a copy's result goes. Answers exactly once: a reply dropped unanswered (the owner
/// thread ended first) answers that the thread did not answer.
struct Reply(Option<Answer>);

impl Reply {
    fn give(mut self, result: Result<(), ClipError>) {
        if let Some(f) = self.0.take() {
            f(result);
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f(Err(WinError::new(
                "clipboard: owner thread did not answer",
                E_FAIL.0,
            )
            .into()));
        }
    }
}

/// The running owner thread.
struct Owner {
    /// The owner window, as a number so it can cross threads.
    hwnd: isize,
    requests: Sender<Request>,
    thread: JoinHandle<()>,
}

/// The owner thread, once started. Held while a copy is handed over; the thread then places
/// copies one at a time, in the order they came.
static OWNER: Mutex<Option<Owner>> = Mutex::new(None);

/// A PNG announced with delayed rendering and not yet handed over.
///
/// Dropping it (the clipboard was emptied, or a newer copy replaced it) tells its encoder to
/// stop: no encode of an older copy keeps running.
struct PendingPng {
    /// Set when the PNG is not wanted any more; the encoder checks it between bands of rows.
    stop: Arc<AtomicBool>,
    /// `None` only once [`PendingPng::bytes`] has taken it.
    job: Option<PngJob>,
}

enum PngJob {
    /// Encoding on its own thread, which holds the picture until the PNG is made and then
    /// lets it go: the PNG is kept, not the full picture.
    Encoding(JoinHandle<Option<Vec<u8>>>),
    /// The thread could not be started: the picture is kept and encoded on request.
    NotStarted(Arc<Bitmap>),
}

impl PendingPng {
    /// Starts encoding `b` in the background.
    fn start(b: Arc<Bitmap>) -> PendingPng {
        let stop = Arc::new(AtomicBool::new(false));
        let told = Arc::clone(&stop);
        let source = Arc::clone(&b);
        let job = match std::thread::Builder::new()
            .name("snip-png".into())
            .spawn(move || {
                // A panic in the encoder leaves the clipboard without its PNG; `catch_panic`
                // also tells Core's crash handler that it is handled, so Core is not
                // restarted for it.
                let png = snip_win::catch_panic(AssertUnwindSafe(|| {
                    encode_png_fast(&source, || told.load(Ordering::Relaxed))
                }))
                .ok()
                .flatten();
                drop(source);
                png
            }) {
            Ok(thread) => {
                drop(b);
                PngJob::Encoding(thread)
            }
            Err(_) => PngJob::NotStarted(b),
        };
        PendingPng {
            stop,
            job: Some(job),
        }
    }

    /// The PNG, waiting for its encoder; empty if it could not be made.
    fn bytes(mut self) -> Vec<u8> {
        let png = match self.job.take() {
            Some(PngJob::Encoding(thread)) => thread.join().ok().flatten(),
            Some(PngJob::NotStarted(b)) => encode_png_fast(&b, || false),
            None => None,
        };
        png.unwrap_or_default()
    }
}

impl Drop for PendingPng {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

thread_local! {
    /// The owner thread's delayed PNG. A `Cell` (taken and set, never borrowed) because the
    /// window procedure is re-entered from inside clipboard calls.
    static PENDING: Cell<Option<PendingPng>> = const { Cell::new(None) };
}

/// Locks `m`, also after a panic elsewhere: the data stays usable.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A window handle back from the number that crossed threads.
fn hwnd_of(raw: isize) -> HWND {
    HWND(raw as *mut core::ffi::c_void)
}

/// Posts `msg` with no arguments to the window `hwnd`.
fn post(hwnd: isize, msg: u32) -> Result<(), WinError> {
    // SAFETY: posting carries no pointers; a stale window only makes the call fail.
    unsafe { PostMessageW(Some(hwnd_of(hwnd)), msg, WPARAM(0), LPARAM(0)) }
        .map_err(|e| win("clipboard: PostMessageW", &e))
}

/// A [`WinError`] from an error of the `windows` crate.
fn win(context: &'static str, e: &windows::core::Error) -> WinError {
    WinError::new(context, e.code().0)
}

/// Hands `content` to the owner thread (starting it if needed) and waits for the result.
fn send(content: Content) -> Result<(), ClipError> {
    let (answer, answered) = mpsc::channel();
    hand_over(
        content,
        Reply(Some(Box::new(move |result| {
            let _ = answer.send(result);
        }))),
    );
    answered
        .recv_timeout(ANSWER_TIMEOUT)
        .map_err(|_| WinError::new("clipboard: owner thread did not answer", E_FAIL.0))?
}

/// Hands `content` to the owner thread (starting it if needed) without waiting; `answer`
/// gets the result there, or here at once when it cannot be handed over.
fn hand_over(content: Content, answer: Reply) {
    let mut owner = lock(&OWNER);
    if owner.as_ref().is_none_or(|o| o.thread.is_finished()) {
        match Owner::start() {
            Ok(o) => *owner = Some(o),
            Err(e) => return answer.give(Err(e.into())),
        }
    }
    let Some(running) = owner.as_ref() else {
        return answer.give(Err(
            WinError::new("clipboard: owner thread", E_FAIL.0).into()
        ));
    };
    if let Err(mpsc::SendError(request)) = running.requests.send(Request { content, answer }) {
        return request.answer.give(Err(
            WinError::new("clipboard: owner thread gone", E_FAIL.0).into()
        ));
    }
    // A failed post means the window is gone and its thread is ending: the request is dropped
    // with the thread's inbox, which answers it, and the next copy starts a new thread.
    let _ = post(running.hwnd, WM_SNIP_REQUEST);
}

impl Owner {
    fn start() -> Result<Owner, WinError> {
        let (requests, inbox) = mpsc::channel::<Request>();
        let (ready, started) = mpsc::channel::<Result<isize, WinError>>();
        let thread = std::thread::Builder::new()
            .name("snip-clipboard".into())
            .spawn(move || owner_thread(&ready, &inbox))
            .map_err(|_| WinError::new("clipboard: start the owner thread", E_FAIL.0))?;
        let hwnd = started
            .recv()
            .map_err(|_| WinError::new("clipboard: owner thread ended", E_FAIL.0))??;
        Ok(Owner {
            hwnd,
            requests,
            thread,
        })
    }
}

/// The owner thread: makes the window, reports it on `ready`, then serves `inbox` and the
/// window's messages until the window is destroyed.
fn owner_thread(ready: &Sender<Result<isize, WinError>>, inbox: &Receiver<Request>) {
    let hwnd = match create_owner_window() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(hwnd.0 as isize));
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid for each call; the loop ends on WM_QUIT (0) or an error (-1).
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if msg.message == WM_SNIP_REQUEST && msg.hwnd == hwnd {
            while let Ok(request) = inbox.try_recv() {
                request.answer.give(place(hwnd, request.content));
            }
            continue;
        }
        // SAFETY: `msg` was filled in by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    drop(PENDING.take());
}

/// The message-only window that owns the clipboard.
fn create_owner_window() -> Result<HWND, WinError> {
    let class = w!("snip_clipboard_owner");
    // SAFETY: no module name means this program's own module.
    let module = unsafe { GetModuleHandleW(None) }.map_err(|e| win("GetModuleHandleW", &e))?;
    let wc = WNDCLASSW {
        lpfnWndProc: Some(owner_proc),
        hInstance: module.into(),
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: `wc` is filled in and the class name is a static string.
    if unsafe { RegisterClassW(&wc) } == 0 {
        let e = windows::core::Error::from_thread();
        if e.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
            return Err(win("RegisterClassW", &e));
        }
    }
    // SAFETY: the class is registered; the strings are static. A message-only window is
    // never shown.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            class,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(module.into()),
            None,
        )
    }
    .map_err(|e| win("CreateWindowExW", &e))
}

/// The clipboard format id of "PNG".
fn png_format() -> u32 {
    // SAFETY: a static NUL-terminated name; registering an existing name returns its id.
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// The owner window's procedure. Runs on the owner thread only.
unsafe extern "system" fn owner_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_RENDERFORMAT => {
            // The asking program has the clipboard open; place the data without opening it.
            if u32::try_from(wp.0).ok() == Some(png_format())
                && let Some(pending) = PENDING.take()
            {
                place_png(pending);
            }
            LRESULT(0)
        }
        WM_RENDERALLFORMATS => {
            render_all(hwnd);
            LRESULT(0)
        }
        WM_DESTROYCLIPBOARD => {
            // The clipboard was emptied (by us or another program): the PNG is not wanted.
            drop(PENDING.take());
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: our own window, on its own thread.
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: the arguments are the ones Windows passed in.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Places a delayed PNG; the clipboard is open (by the asker, or by [`render_all`]).
fn place_png(pending: PendingPng) {
    let bytes = pending.bytes();
    if bytes.is_empty() {
        return;
    }
    if let Ok(memory) = global_with(bytes.len(), |out| out.copy_from_slice(&bytes)) {
        let _ = put(png_format(), memory);
    }
}

/// Before the owner window is destroyed: places every delayed format, if we still own the
/// clipboard.
fn render_all(hwnd: HWND) {
    let Some(pending) = PENDING.take() else {
        return;
    };
    let Ok(_open) = open_clipboard(Some(hwnd)) else {
        return;
    };
    // SAFETY: the clipboard is open on this thread.
    if unsafe { GetClipboardOwner() }.ok() == Some(hwnd) {
        place_png(pending);
    }
}

/// Empties the clipboard, taking ownership, and places `content`. Runs on the owner thread.
fn place(hwnd: HWND, content: Content) -> Result<(), ClipError> {
    if let Content::Image(b) = &content
        && !is_valid(b)
    {
        return Err(WinError::new("copy_image: empty or malformed bitmap", E_INVALIDARG.0).into());
    }
    let _open = open_clipboard(Some(hwnd))?;
    // SAFETY: the clipboard is open on this thread with our window. Emptying it sends us
    // WM_DESTROYCLIPBOARD, which drops an older pending PNG.
    unsafe { EmptyClipboard() }.map_err(|e| win("EmptyClipboard", &e))?;
    match content {
        Content::Image(b) => {
            let len = dibv5_len(b.size)
                .ok_or_else(|| WinError::new("copy_image: bitmap too large", E_INVALIDARG.0))?;
            let memory = global_with(len, |out| write_dibv5(&b, out))?;
            put(u32::from(CF_DIBV5.0), memory)?;
            put_delayed(png_format())?;
            PENDING.set(Some(PendingPng::start(b)));
        }
        Content::Text(s) => {
            let units: Vec<u16> = s.encode_utf16().chain([0]).collect();
            let memory = global_with(units.len() * 2, |out| {
                for (pair, unit) in out.as_chunks_mut::<2>().0.iter_mut().zip(&units) {
                    *pair = unit.to_le_bytes();
                }
            })?;
            put(u32::from(CF_UNICODETEXT.0), memory)?;
        }
        Content::Files(paths) => {
            let list = drop_files_block(&paths);
            let memory = global_with(list.len(), |out| out.copy_from_slice(&list))?;
            put(u32::from(CF_HDROP.0), memory)?;
            let effect = DROPEFFECT_COPY.0.to_le_bytes();
            let memory = global_with(effect.len(), |out| out.copy_from_slice(&effect))?;
            put(drop_effect_format(), memory)?;
        }
    }
    Ok(())
}

// ---------- Clipboard calls ----------

/// The clipboard, open on this thread until dropped.
struct Opened;

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: an `Opened` exists only after OpenClipboard succeeded on this thread.
        let _ = unsafe { CloseClipboard() };
    }
}

/// Opens the clipboard for `owner`, retrying a busy one [`OPEN_RETRIES`] times.
fn open_clipboard(owner: Option<HWND>) -> Result<Opened, ClipError> {
    for attempt in 0..=OPEN_RETRIES {
        if attempt > 0 {
            std::thread::sleep(RETRY_GAP);
        }
        // SAFETY: `owner` is our own window or none.
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return Ok(Opened);
        }
    }
    Err(ClipError::Busy)
}

/// Movable global memory of `len` bytes, filled by `fill`, as SetClipboardData wants it.
fn global_with(len: usize, fill: impl FnOnce(&mut [u8])) -> Result<HGLOBAL, WinError> {
    // SAFETY: plain allocation; freed below on failure or owned by the clipboard on success.
    let memory =
        unsafe { GlobalAlloc(GMEM_MOVEABLE, len.max(1)) }.map_err(|e| win("GlobalAlloc", &e))?;
    // SAFETY: `memory` was just allocated and is not locked.
    let data = unsafe { GlobalLock(memory) }.cast::<u8>();
    if data.is_null() {
        let e = windows::core::Error::from_thread();
        // SAFETY: nobody else knows of `memory` yet.
        let _ = unsafe { GlobalFree(Some(memory)) };
        return Err(win("GlobalLock", &e));
    }
    // SAFETY: the locked block holds at least `len` bytes and only this slice refers to it
    // until it is unlocked below.
    fill(unsafe { std::slice::from_raw_parts_mut(data, len) });
    // SAFETY: matches the lock above. It reports a "failure" with no error code when the
    // lock count reaches zero, which is the expected case, so the result is ignored.
    let _ = unsafe { GlobalUnlock(memory) };
    Ok(memory)
}

/// SetClipboardData with `memory`; frees it if the clipboard did not take it.
fn put(format: u32, memory: HGLOBAL) -> Result<(), WinError> {
    // SAFETY: the clipboard is open on this thread (or we are answering WM_RENDERFORMAT), and
    // `memory` is an unlocked movable block. On success the system owns it.
    if let Err(e) = unsafe { SetClipboardData(format, Some(HANDLE(memory.0))) } {
        // SAFETY: the clipboard did not take `memory`, so it is still ours.
        let _ = unsafe { GlobalFree(Some(memory)) };
        return Err(win("SetClipboardData", &e));
    }
    Ok(())
}

/// Announces `format` with delayed rendering.
fn put_delayed(format: u32) -> Result<(), WinError> {
    // With a null handle SetClipboardData returns NULL on success too, which the bindings
    // report as an error carrying the last error: only a non-zero last error is a failure.
    // SAFETY: plain calls; the clipboard is open on this thread.
    unsafe { SetLastError(WIN32_ERROR(0)) };
    // SAFETY: as above; no memory changes hands.
    match unsafe { SetClipboardData(format, None) } {
        Ok(_) => Ok(()),
        Err(e) if e.code().is_ok() => Ok(()),
        Err(e) => Err(win("SetClipboardData (delayed)", &e)),
    }
}

/// A copy of the bytes of `format`; the clipboard must be open on this thread.
fn clipboard_bytes(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the clipboard is open; the handle stays valid until it is closed, and the
    // block is read only while locked.
    unsafe {
        let handle = GetClipboardData(format).ok()?;
        let memory = HGLOBAL(handle.0);
        let data = GlobalLock(memory).cast::<u8>().cast_const();
        if data.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(data, GlobalSize(memory)).to_vec();
        let _ = GlobalUnlock(memory);
        Some(bytes)
    }
}

// ---------- CF_DIBV5 ----------

/// Size of BITMAPV5HEADER.
const V5_HEADER: usize = 124;
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
/// `LCS_sRGB`: the colours are sRGB.
const LCS_SRGB: u32 = 0x7352_4742;
/// `LCS_GM_IMAGES`: perceptual rendering intent.
const LCS_GM_IMAGES: u32 = 4;
/// 96 dots per inch, in pixels per metre.
const PELS_PER_METRE_96DPI: u32 = 3780;
const RED_MASK: u32 = 0x00ff_0000;
const GREEN_MASK: u32 = 0x0000_ff00;
const BLUE_MASK: u32 = 0x0000_00ff;
const ALPHA_MASK: u32 = 0xff00_0000;

/// Bytes of a CF_DIBV5 of `size`, or `None` if Windows could not describe it (a side over
/// `i32::MAX` or a pixel block over 4 GiB).
fn dibv5_len(size: Size) -> Option<usize> {
    i32::try_from(size.w).ok()?;
    i32::try_from(size.h).ok()?;
    let pixels = u32::try_from(u64::from(size.w) * u64::from(size.h) * 4).ok()?;
    (pixels as usize).checked_add(V5_HEADER)
}

/// Writes `b` as a CF_DIBV5: BITMAPV5HEADER, 32-bit BI_BITFIELDS with an alpha mask, sRGB,
/// bottom-up rows, straight alpha. `out` is [`dibv5_len`] bytes long.
fn write_dibv5(b: &Bitmap, out: &mut [u8]) {
    let (w, h) = (b.size.w, b.size.h);
    let fields: [u32; V5_HEADER / 4] = [
        V5_HEADER as u32,
        w,
        h,              // positive height: bottom-up
        1 | (32 << 16), // one plane, 32 bits per pixel
        BI_BITFIELDS,
        w.saturating_mul(h).saturating_mul(4),
        PELS_PER_METRE_96DPI,
        PELS_PER_METRE_96DPI,
        0, // colours used
        0, // important colours
        RED_MASK,
        GREEN_MASK,
        BLUE_MASK,
        ALPHA_MASK,
        LCS_SRGB,
        // Endpoints (9), gamma (3): unused with sRGB.
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        LCS_GM_IMAGES,
        0, // profile data
        0, // profile size
        0, // reserved
    ];
    let (header, pixels) = out.split_at_mut(V5_HEADER.min(out.len()));
    for (slot, field) in header.as_chunks_mut::<4>().0.iter_mut().zip(fields) {
        *slot = field.to_le_bytes();
    }
    let stride = w as usize * 4;
    if stride == 0 {
        return;
    }
    for (dst, src) in pixels
        .chunks_exact_mut(stride)
        .zip(b.bgra.chunks_exact(stride).rev())
    {
        // Most rows of a screenshot are opaque, where straight and premultiplied alpha agree.
        if src.as_chunks::<4>().0.iter().all(|p| p[3] == 255) {
            dst.copy_from_slice(src);
            continue;
        }
        for (d, s) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0)
        {
            *d = unpremultiply(*s);
        }
    }
}

fn read_u32(b: &[u8], at: usize) -> Option<u32> {
    let bytes = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// A packed 32-bit DIB (CF_DIB or CF_DIBV5 contents, BGRA byte order) as a premultiplied
/// bitmap. Alpha is straight; a 32-bit BI_RGB DIB whose alpha bytes are all 0 is opaque.
fn decode_dib(b: &[u8]) -> Option<Bitmap> {
    let header = read_u32(b, 0)? as usize;
    if ![40, 52, 56, 108, 124].contains(&header) {
        return None;
    }
    let w = u32::try_from(read_u32(b, 4)? as i32).ok()?;
    let height = read_u32(b, 8)? as i32;
    let bits = read_u32(b, 12)? >> 16;
    let compression = read_u32(b, 16)?;
    let colours = read_u32(b, 32)? as usize;
    if bits != 32 || w == 0 || height == 0 {
        return None;
    }
    let mut offset = header;
    match compression {
        BI_RGB => {}
        BI_BITFIELDS => {
            // Right after the 40-byte header, or inside a larger one at the same place.
            let masks = [read_u32(b, 40)?, read_u32(b, 44)?, read_u32(b, 48)?];
            if masks != [RED_MASK, GREEN_MASK, BLUE_MASK] {
                return None;
            }
            if header == 40 {
                offset += 12;
            }
        }
        _ => return None,
    }
    offset = offset.checked_add(colours.checked_mul(4)?)?;
    let h = height.unsigned_abs();
    let stride = w as usize * 4;
    let data = b.get(offset..)?.get(..stride.checked_mul(h as usize)?)?;
    let alpha_used = data.as_chunks::<4>().0.iter().any(|p| p[3] != 0);
    let mut bgra = Vec::with_capacity(data.len());
    let mut push_row = |row: &[u8]| {
        for &[pb, pg, pr, pa] in row.as_chunks::<4>().0 {
            let a = if alpha_used { pa } else { 255 };
            bgra.extend_from_slice(&premultiply([pb, pg, pr, a]));
        }
    };
    if height < 0 {
        data.chunks_exact(stride).for_each(&mut push_row);
    } else {
        data.chunks_exact(stride).rev().for_each(&mut push_row);
    }
    Some(Bitmap {
        size: Size { w, h },
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counting() -> (Reply, Receiver<Result<(), ClipError>>) {
        let (tx, rx) = mpsc::channel();
        let reply = Reply(Some(Box::new(move |r| {
            let _ = tx.send(r);
        })));
        (reply, rx)
    }

    /// The pixels of `write_dibv5` as they were before opaque rows were copied whole: every
    /// pixel through `unpremultiply`, rows bottom-up. The header is not under test.
    fn dibv5_reference(b: &Bitmap) -> Vec<u8> {
        let mut out = dibv5(b);
        out[V5_HEADER..].fill(0xEE);
        let stride = b.size.w as usize * 4;
        for (dst, src) in out[V5_HEADER..]
            .chunks_exact_mut(stride)
            .zip(b.bgra.chunks_exact(stride).rev())
        {
            for (d, s) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                *d = unpremultiply(*s);
            }
        }
        out
    }

    fn dibv5(b: &Bitmap) -> Vec<u8> {
        let mut out = vec![0xEE; dibv5_len(b.size).unwrap()];
        write_dibv5(b, &mut out);
        out
    }

    #[test]
    fn the_dibv5_is_the_same_as_unpremultiplying_every_pixel() {
        let (w, h) = (37u32, 9u32);
        let mut opaque = Bitmap::new(Size { w, h });
        for (i, px) in opaque.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8, 255];
        }
        // Opaque rows, rows with one partly transparent or transparent pixel, a row with
        // colours above alpha (invalid input, capped).
        let mut partly = opaque.clone();
        let mut set = |x: u32, y: u32, px: [u8; 4]| {
            let at = ((y * w + x) * 4) as usize;
            partly.bgra[at..at + 4].copy_from_slice(&px);
        };
        set(0, 1, [10, 20, 30, 128]);
        set(36, 2, [0, 0, 0, 0]);
        set(18, 4, [200, 3, 90, 51]);
        for x in 0..w {
            set(x, 7, [250, 128, 3, 100 + x as u8]);
        }
        for b in [&opaque, &partly] {
            assert_eq!(dibv5(b), dibv5_reference(b));
        }
    }

    #[test]
    fn the_kept_picture_is_let_go_once_the_png_is_made() {
        let b = Arc::new(crate::encode::tests::pattern(64, 48));
        let expected = decode_png(&crate::encode::encode_png(&b));
        let picture = Arc::downgrade(&b);
        let pending = PendingPng::start(b);
        // Nobody asked for the PNG yet; the picture goes as soon as the encoder is done.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while picture.strong_count() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(picture.strong_count(), 0, "the full picture is still kept");
        assert_eq!(decode_png(&pending.bytes()), expected);
    }

    #[test]
    fn a_replaced_png_tells_its_encoder_to_stop() {
        let b = Arc::new(crate::encode::tests::pattern(16, 16));
        let older = PendingPng::start(Arc::clone(&b));
        let stop = Arc::clone(&older.stop);
        // As `place` does for a newer copy (and WM_DESTROYCLIPBOARD for an emptied clipboard).
        let slot = Cell::new(Some(older));
        slot.set(Some(PendingPng::start(Arc::clone(&b))));
        assert!(stop.load(Ordering::Relaxed), "the older encode goes on");
        let newer = slot.take().unwrap();
        assert!(!newer.stop.load(Ordering::Relaxed));
        assert_eq!(decode_png(&newer.bytes()).as_ref(), Some(&*b));
    }

    #[test]
    fn a_reply_answers_once() {
        let (reply, rx) = counting();
        reply.give(Ok(()));
        assert_eq!(rx.try_recv(), Ok(Ok(())));
        // Given, then dropped: no second answer.
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_reply_dropped_unanswered_reports_a_failure() {
        let (reply, rx) = counting();
        let request = Request {
            content: Content::Text(String::new()),
            answer: reply,
        };
        // As when the owner thread ends with the request still in its inbox.
        drop(request);
        assert!(matches!(rx.try_recv(), Ok(Err(ClipError::Win(_)))));
        assert!(rx.try_recv().is_err());
    }
}
