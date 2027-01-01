//! The clipboard.
//!
//! Every write goes through one owner window on its own thread with a message loop (the
//! thread `snip-clipboard`, started ahead by [`start_clipboard_thread`] or else by the first
//! copy). A copied picture is placed as CF_DIBV5 (32-bit, straight alpha, sRGB) at once;
//! "PNG" is announced with delayed rendering, encoded in the background if needed, and handed
//! over when a program asks for it (`WM_RENDERFORMAT`). [`flush_clipboard`] renders what is
//! still delayed and ends the thread, so the picture stays pasteable after snip exits.

use std::cell::Cell;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, Size};
use snip_win::WinError;
pub use snip_win::clipboard_number;
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, SetLastError,
    WIN32_ERROR, WPARAM,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GHND, GLOBAL_ALLOC_FLAGS, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostMessageW,
    PostQuitMessage, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_DESTROYCLIPBOARD,
    WM_RENDERALLFORMATS, WM_RENDERFORMAT,
};
use windows::core::{PCWSTR, w};

use crate::encode::{
    copy_row_premultiplied_scalar, decode_pasted_png, decode_png, encode_png_fast,
    encode_png_fast_atomic, is_valid, pastable,
};
use crate::save::EditedPicture;

/// Why a copy failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClipError {
    /// Another program kept the clipboard open through every retry.
    #[error("the clipboard is held by another program")]
    Busy,
    /// Something was copied after this copy was asked for ([`ClipTicket`]); it stays.
    #[error("something newer is on the clipboard")]
    Newer,
    /// Windows was still placing it when the wait ended: it may be on the clipboard yet, so
    /// a file it names has to stay.
    #[error("the clipboard did not answer in time")]
    Unknown,
    /// A Windows call failed.
    #[error(transparent)]
    Win(#[from] WinError),
}

/// When a copy was asked for. A picture may come long after (it is read back from the
/// graphics card, or an edit's copy is held): it is placed only if nothing was copied since,
/// here or in another program. Taking one reads a number, and never opens the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipTicket {
    /// Windows' count of the clipboard's changes then; 0 when it does not tell.
    sequence: u32,
    /// This copy among this program's own.
    order: u64,
}

/// The newest copy of this program's that was placed ([`ClipTicket::order`]).
static PLACED: AtomicU64 = AtomicU64::new(0);

impl ClipTicket {
    /// For a copy asked for now.
    pub fn now() -> ClipTicket {
        Self::at_sequence(clipboard_number())
    }

    /// Reserve a copy at the sequence read when its action was requested.
    pub fn at_sequence(sequence: u32) -> ClipTicket {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        ClipTicket {
            sequence,
            order: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Whether the copy may replace what the clipboard holds, whose count is `sequence`.
    /// What this program put there itself (`own`) is told apart by its order, as a paste of
    /// its PNG counts as a change too.
    fn may_replace(self, own: bool, sequence: impl FnOnce() -> u32, placed: u64) -> bool {
        // A later local copy rules this one out even if Windows has changed
        // owners again and cannot tell us the sequence number.
        if self.order <= placed {
            return false;
        }
        if own || self.sequence == 0 {
            return true;
        }
        let current = sequence();
        self.sequence == current || current == 0
    }

    /// A later copy from this process has already claimed the clipboard.
    /// Use this to stop expensive preparation. A false result still needs
    /// the full check under the clipboard lock, including the OS sequence.
    pub fn superseded(self) -> bool {
        self.superseded_by(PLACED.load(Ordering::Relaxed))
    }

    fn superseded_by(self, placed: u64) -> bool {
        self.order < placed
    }

    /// [`ClipTicket::may_replace`] for the clipboard as it is, open on this thread for the
    /// owner window `hwnd`, so that nothing changes it before it is emptied.
    /// On success, tells whether another window owns the previous copy.
    fn check(self, hwnd: HWND) -> Result<bool, ClipError> {
        // SAFETY: plain query; the clipboard is open on this thread.
        let owner = unsafe { GetClipboardOwner() }.ok();
        let own = owner == Some(hwnd);
        if self.may_replace(own, clipboard_number, PLACED.load(Ordering::Relaxed)) {
            Ok(owner.is_some() && !own)
        } else {
            Err(ClipError::Newer)
        }
    }

    fn placed(self) {
        PLACED.store(self.order, Ordering::Relaxed);
    }
}

/// A clipboard manager or browser reading the last copy usually releases the clipboard
/// within a millisecond. Retry quickly at first, then space the attempts out over
/// about 100 ms in all.
const RETRY_GAPS: [Duration; 9] = [
    Duration::from_micros(250),
    Duration::from_micros(500),
    Duration::from_millis(1),
    Duration::from_millis(2),
    Duration::from_millis(4),
    Duration::from_millis(8),
    Duration::from_millis(16),
    Duration::from_millis(32),
    Duration::from_millis(40),
];
/// How long a copy waits for the owner thread. Far above a normal copy, which takes
/// milliseconds; reached only if the owner thread is stuck.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// Posted to the owner window: requests are waiting in its channel.
const WM_SNIP_REQUEST: u32 = WM_APP + 1;

/// Puts `b` on the clipboard, replacing what was there: CF_DIBV5 at once, PNG on request.
///
/// Returns once the bitmap is placed; the PNG is encoded in the background. A busy clipboard
/// is retried for about 100 ms ([`RETRY_GAPS`]), then [`ClipError::Busy`] is returned.
pub fn copy_image(b: Arc<Bitmap>) -> Result<(), ClipError> {
    send(Content::Image(Dib::Of(b), ClipPng::default()))
}

/// Like [`copy_image`] for a pin's own Facet-encoded PNG, asked for at `ticket`. Call off
/// the UI thread: the immediate bitmap is decoded here, and a delayed paste uses these same
/// PNG bytes.
pub fn copy_pin_png(png: Arc<Vec<u8>>, ticket: ClipTicket) -> Result<(), ClipError> {
    if ticket.superseded() {
        return Err(ClipError::Newer);
    }
    send_asked(pin_image(png)?, ticket)
}

fn pin_image(png: Arc<Vec<u8>>) -> Result<Content, ClipError> {
    let bitmap = decode_png(&png)
        .ok_or_else(|| WinError::new("copy_pin_png: invalid picture", E_INVALIDARG.0))?;
    Ok(Content::Image(
        Dib::Of(Arc::new(bitmap)),
        ClipPng::made(png),
    ))
}

/// [`copy_image`] without waiting: hands `b` to the clipboard's thread and returns at once.
/// `done` gets the result and measurements for `ticket`, exactly once, on the clipboard's
/// thread right after the bitmap is placed (or on this thread if `b` cannot be handed over).
/// Copies are placed in the order they were asked for.
///
/// The returned [`ClipPng`] gets the clipboard's PNG of `b` once its background encode is
/// done, so it can serve elsewhere without a second encode.
pub fn copy_image_timed(
    b: Arc<Bitmap>,
    ticket: ClipTicket,
    done: impl FnOnce(Result<(), ClipError>, PlaceSteps) + Send + 'static,
) -> ClipPng {
    copy_timed(Dib::Of(b), ticket, done)
}

/// Like [`copy_image_timed`] for an immutable crop and its replacement
/// rows. The owner writes them directly into the clipboard block.
pub fn copy_rows_timed(
    rows: Arc<EditedPicture>,
    ticket: ClipTicket,
    done: impl FnOnce(Result<(), ClipError>, PlaceSteps) + Send + 'static,
) -> ClipPng {
    copy_timed(Dib::Rows(rows), ticket, done)
}

fn copy_timed(
    dib: Dib,
    ticket: ClipTicket,
    done: impl FnOnce(Result<(), ClipError>, PlaceSteps) + Send + 'static,
) -> ClipPng {
    let png = ClipPng::default();
    hand_over(
        Payload::Direct(Content::Image(dib, png.clone())),
        ticket,
        Reply(Some(Box::new(done))),
    );
    png
}

/// [`copy_image_timed`] for a picture whose CF_DIBV5 was written straight from where its
/// pixels were ([`DibBlock::new`]), before the picture itself is in: `block` is placed at
/// once, and the PNG is made from the picture `picture` brings once it comes (none if its
/// sender goes first). `done` and the order of copies are as [`copy_image_timed`] has them.
pub fn copy_dib_timed(
    block: DibBlock,
    picture: PictureReceiver,
    ticket: ClipTicket,
    done: impl FnOnce(Result<(), ClipError>, PlaceSteps) + Send + 'static,
) -> ClipPng {
    copy_timed(Dib::Made(block, picture), ticket, done)
}

/// The copied picture's PNG, supplied by a pin or made by `encode_png_fast`. Stays
/// empty when the encode was stopped (a newer copy replaced it first) or failed.
#[derive(Clone, Default)]
pub struct ClipPng(Arc<OnceLock<Arc<Vec<u8>>>>);

impl ClipPng {
    /// One already holding `png`.
    pub fn made(png: Arc<Vec<u8>>) -> ClipPng {
        let made = ClipPng::default();
        made.set(&png);
        made
    }

    /// The PNG, if the clipboard's encode has finished.
    pub fn get(&self) -> Option<Arc<Vec<u8>>> {
        self.0.get().cloned()
    }

    fn set(&self, png: &Arc<Vec<u8>>) {
        let _ = self.0.set(Arc::clone(png));
    }
}

/// How this copy went on the owner thread, delivered with its result for
/// Core's `capture: on the clipboard` line. `*_ms` are milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlaceSteps {
    /// The copy started the owner thread: none was running ([`start_clipboard_thread`]).
    pub started_owner: bool,
    /// From the copy being handed over to the owner thread taking it up (with the thread's
    /// start when `started_owner`).
    pub wait_ms: f64,
    /// Opening the clipboard, with any waits for another program holding it open.
    pub open_ms: f64,
    /// Attempts to open it that found it busy.
    pub open_retries: u32,
    /// Emptying it, which waits for the previous owner's window to answer
    /// `WM_DESTROYCLIPBOARD`.
    pub empty_ms: f64,
    /// The previous owner was another window (another program, most often).
    pub other_owner: bool,
    /// Placing the data and announcing the delayed formats.
    pub set_ms: f64,
    /// Closing it, which tells the programs that listen for clipboard changes.
    pub close_ms: f64,
    /// Handing the PNG to its encoder (with the encoder thread's start on its first use).
    pub png_ms: f64,
    /// Whether DIBV5 was placed even when registering delayed PNG then failed.
    pub dib_placed: bool,
}

/// Starts the owner thread (with its window) and the PNG encoder's thread now, at an idle
/// moment, rather than inside the first copy: a thread's start in a process with the
/// graphics drivers loaded is slow (each loaded DLL is told of it), and the first copy
/// after Core's start waited for both. Idle, they wait for work at no cost. Copies
/// arriving during startup can queue without waiting for the window.
pub fn start_clipboard_thread() {
    let start = lock(&OWNER).begin();
    if start {
        // Core already calls this on its preload thread.
        started(&OWNER, Owner::start(), post);
    }
    let _ = png_worker();
}

/// Milliseconds since `t`.
fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Puts `s` on the clipboard as Unicode text, replacing what was there. Retries as
/// [`copy_image`] does.
pub fn copy_text(s: &str) -> Result<(), ClipError> {
    send(Content::Text(s.to_owned()))
}

/// Like [`copy_text`], without waiting. The request keeps its place among
/// copies from the moment of this call. `done` receives the actual outcome
/// on the clipboard thread or, on a handoff failure, on the reporting thread.
pub fn copy_text_then(
    text: impl Into<String>,
    done: impl FnOnce(Result<(), ClipError>) + Send + 'static,
) {
    let ticket = ClipTicket::now();
    hand_over(
        Payload::Direct(Content::Text(text.into())),
        ticket,
        Reply(Some(Box::new(move |result, _| done(result)))),
    );
}

/// Puts `paths` on the clipboard as files, replacing what was there: CF_HDROP plus
/// "Preferred DropEffect" set to copy, so a paste in Explorer or a chat app copies the files.
/// Retries as [`copy_image`] does. `paths` must not be empty.
pub fn copy_files_asked(paths: &[PathBuf], ticket: ClipTicket) -> Result<(), ClipError> {
    if paths.is_empty() {
        return Err(WinError::new("copy_files: no paths", E_INVALIDARG.0).into());
    }
    send_asked(Content::Files(paths.to_vec()), ticket)
}

/// Like [`copy_files_asked`] for one file, without waiting: `done` is called with the outcome, on
/// the clipboard's own thread (or here at once if that cannot start).
pub fn copy_file_then(path: PathBuf, done: impl FnOnce(Result<(), ClipError>) + Send + 'static) {
    hand_over(
        Payload::Direct(Content::Files(vec![path])),
        ClipTicket::now(),
        Reply(Some(Box::new(move |result, _| done(result)))),
    );
}

/// The files the clipboard holds now, none when it holds something else (that is asked
/// without opening it). `None` when they cannot be read, as while another program has it
/// open. The paths are the user's: to compare in memory, never to log or store.
pub fn clipboard_files() -> Option<Vec<PathBuf>> {
    // SAFETY: a plain call; the clipboard need not be open.
    if unsafe { IsClipboardFormatAvailable(u32::from(CF_HDROP.0)) }.is_err() {
        return Some(Vec::new());
    }
    read_files().map(|(paths, _)| paths)
}

/// Renders every format still delayed, then closes the owner window and ends its thread.
///
/// Core calls this once on exit, before the process ends: without it the PNG form is lost
/// (the bitmap stays). Blocks until a pending PNG is encoded and placed. A later copy starts
/// a new owner thread. Returns false if the owner could not be closed cleanly.
pub fn flush_clipboard() -> bool {
    flush_owner(|| close_owner_with(&OWNER, post))
}

fn flush_owner(mut close: impl FnMut() -> Option<Closing>) -> bool {
    for attempt in 0..2 {
        if attempt != 0 {
            // A full message queue can drain while we wait outside the service lock.
            std::thread::sleep(Duration::from_millis(1));
        }
        match close() {
            None => return true,
            Some(Closing::Ready(owner)) => return owner.thread.join().is_ok(),
            Some(Closing::Starting(done)) => match done.recv() {
                Ok(CloseResult::Finished) => return true,
                Ok(CloseResult::Failed) | Err(_) => return false,
                Ok(CloseResult::Refused) => {}
            },
            Some(Closing::Missed) => {}
        }
    }
    false
}

/// [`flush_clipboard`], waiting at most `limit` (at the session's end). Whether it was done
/// in time.
pub fn flush_clipboard_within(limit: Duration) -> bool {
    let at = Instant::now();
    close_owner_with(&OWNER, post)
        .is_none_or(|closing| closing.within(limit.saturating_sub(at.elapsed())))
}

/// Only a refused post leaves a live owner for a second attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseResult {
    Finished,
    Refused,
    Failed,
}

enum Closing {
    Ready(Owner),
    /// The starter closes the window behind the copies already in line,
    /// even if the caller's budget runs out.
    Starting(Receiver<CloseResult>),
    /// The owner is still live. The next flush can try again.
    Missed,
}

impl Closing {
    fn within(self, limit: Duration) -> bool {
        let ended = match self {
            Self::Ready(o) => o.ended,
            Self::Starting(done) => done,
            Self::Missed => return false,
        };
        ended.recv_timeout(limit) == Ok(CloseResult::Finished)
    }
}

/// Has the owner window close, if there is one: Windows sends WM_RENDERALLFORMATS before it
/// goes. Its thread ends then.
fn close_owner_with(
    service: &Mutex<Service>,
    post: impl FnOnce(isize, u32) -> Result<(), WinError>,
) -> Option<Closing> {
    let mut slot = lock(service);
    if let Service::Starting { close, .. } = &mut *slot {
        let (done, ended) = mpsc::channel();
        close.push(done);
        return Some(Closing::Starting(ended));
    }
    if let Service::Ready(owner) = &*slot
        && !owner.request_close(post)
    {
        return Some(Closing::Missed);
    }
    let Service::Ready(owner) = std::mem::take(&mut *slot) else {
        return None;
    };
    Some(Closing::Ready(owner))
}

/// The picture on the clipboard as a premultiplied bitmap, for tests.
///
/// Reads both the PNG and the CF_DIBV5 form when present (asking for the PNG triggers delayed
/// rendering). `None` if the clipboard cannot be opened, holds no picture, or the two forms
/// differ.
pub fn read_image() -> Option<Bitmap> {
    let open = open_clipboard(None).ok()?;
    let png = open
        .bytes(png_format())
        .and_then(|b| decode_png(b.as_ref()));
    let dib = open
        .bytes(u32::from(CF_DIBV5.0))
        .and_then(|b| decode_dib(b.as_ref()));
    match (png, dib) {
        (Some(png), Some(dib)) => (png == dib).then_some(png),
        (png, dib) => png.or(dib),
    }
}

/// The last useful reason no supported format yielded an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteFailure {
    /// The clipboard changed since Home asked for this paste.
    Changed,
    /// Opening the clipboard exhausted its retries.
    Busy,
    /// None of the picture formats was offered.
    Empty,
    /// Windows could not return a listed format.
    Read,
    /// The offered data did not decode.
    Invalid,
}

/// The picture on the clipboard as a premultiplied bitmap, for "Pin from clipboard": its
/// "PNG" when there is one (it keeps transparency exactly), else its CF_DIBV5, else its
/// CF_DIB (Windows makes these from a CF_BITMAP). Returns the format alongside the picture.
/// A delayed format may wait on another program, and the whole picture is decoded.
/// Call this off the UI thread.
pub fn paste_result() -> Result<(Bitmap, &'static str), PasteFailure> {
    read_image_formats(&open_for_paste()?)
}

fn open_for_paste() -> Result<Opened, PasteFailure> {
    open_clipboard(None).map_err(|e| match e {
        ClipError::Busy => PasteFailure::Busy,
        ClipError::Win(_) | ClipError::Newer | ClipError::Unknown => PasteFailure::Read,
    })
}

fn read_image_formats(open: &Opened) -> Result<(Bitmap, &'static str), PasteFailure> {
    read_picture(
        || open.read_format(png_format()),
        || open.read_format(u32::from(CF_DIBV5.0)),
        || open.read_format(u32::from(CF_DIB.0)),
    )
}

/// What Home can open on Ctrl+V, in order of preference.
#[derive(Debug)]
pub enum Pasted {
    /// A decoded picture and the format it came from.
    Image(Bitmap, &'static str),
    /// A file copied in Explorer, still to be checked by Core.
    File(PathBuf),
}

/// Check the sequence after opening and before requesting any delayed format (rendering
/// can itself advance the sequence). Keep the clipboard open through the file fallback.
pub fn paste_for_open(sequence: u32) -> Result<Pasted, PasteFailure> {
    let open = open_for_paste()?;
    requested_paste(
        sequence,
        clipboard_number(),
        || read_image_formats(&open),
        || {
            open.read_format(u32::from(CF_HDROP.0))?
                .map(|bytes| parse_drop_files(bytes.as_ref()).ok_or(PasteFailure::Read))
                .transpose()
        },
    )
}

fn requested_paste(
    sequence: u32,
    current: u32,
    image: impl FnOnce() -> Result<(Bitmap, &'static str), PasteFailure>,
    files: impl FnOnce() -> Result<Option<Vec<PathBuf>>, PasteFailure>,
) -> Result<Pasted, PasteFailure> {
    if sequence == 0 || current == 0 {
        return Err(PasteFailure::Read);
    }
    if sequence != current {
        return Err(PasteFailure::Changed);
    }
    match image() {
        Ok((bitmap, format)) => Ok(Pasted::Image(bitmap, format)),
        Err(why @ (PasteFailure::Empty | PasteFailure::Read)) => match files()? {
            Some(mut files) if files.len() == 1 => Ok(Pasted::File(files.remove(0))),
            _ => Err(why),
        },
        Err(why) => Err(why),
    }
}

fn read_picture<B: AsRef<[u8]>>(
    png: impl FnOnce() -> Result<Option<B>, PasteFailure>,
    dibv5: impl FnOnce() -> Result<Option<B>, PasteFailure>,
    dib: impl FnOnce() -> Result<Option<B>, PasteFailure>,
) -> Result<(Bitmap, &'static str), PasteFailure> {
    let mut why = PasteFailure::Empty;
    let mut decode = |data: Result<Option<B>, PasteFailure>, format: &'static str| {
        let bytes = match data {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return None,
            Err(e) => {
                why = e;
                return None;
            }
        };
        let picture = if format == "png" {
            decode_pasted_png(bytes.as_ref())
        } else {
            decode_dib(bytes.as_ref())
        };
        why = PasteFailure::Invalid;
        picture
            .filter(|b| b.size.w > 0 && b.size.h > 0)
            .map(|b| (b, format))
    };
    decode(png(), "png")
        .or_else(|| decode(dibv5(), "dibv5"))
        .or_else(|| decode(dib(), "dib"))
        .ok_or(why)
}

/// The Unicode text on the clipboard, up to its terminating zero. `None` if the
/// clipboard cannot be opened or holds no text.
pub fn read_text() -> Option<String> {
    let open = open_clipboard(None).ok()?;
    let bytes = open.bytes(u32::from(CF_UNICODETEXT.0))?;
    let units: Vec<u16> = bytes
        .as_ref()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|u| *u != 0)
        .collect();
    String::from_utf16(&units).ok()
}

/// The files on the clipboard (CF_HDROP) and the "Preferred DropEffect" next to them.
/// `None` if the clipboard cannot be opened or holds no files.
pub fn read_files() -> Option<(Vec<PathBuf>, Option<u32>)> {
    let open = open_clipboard(None).ok()?;
    let paths = parse_drop_files(open.bytes(u32::from(CF_HDROP.0))?.as_ref())?;
    let effect = open
        .bytes(drop_effect_format())
        .and_then(|b| Some(u32::from_le_bytes(b.as_ref().get(..4)?.try_into().ok()?)));
    Some((paths, effect))
}

/// The DROPFILES block for `paths`: a 20-byte header (offset to the list, point, non-client
/// flag, wide flag) and the paths as UTF-16, each ended by a zero, the list by one more.
pub(crate) fn drop_files_block(paths: &[PathBuf]) -> Vec<u8> {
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
pub(crate) fn parse_drop_files(block: &[u8]) -> Option<Vec<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    let offset = usize::try_from(u32::from_le_bytes(block.get(..4)?.try_into().ok()?)).ok()?;
    let wide = u32::from_le_bytes(block.get(16..20)?.try_into().ok()?);
    if offset < 20 || wide == 0 {
        return None;
    }
    let mut paths = Vec::new();
    let mut name = Vec::new();
    for &pair in block.get(offset..)?.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(pair);
        if unit != 0 {
            name.push(unit);
        } else if name.is_empty() {
            // Only a second terminator ends the list. Ignore allocation padding.
            return (!paths.is_empty()).then_some(paths);
        } else {
            paths.push(PathBuf::from(std::ffi::OsString::from_wide(&name)));
            name.clear();
        }
    }
    None
}

/// The clipboard format id of "Preferred DropEffect" (cached once registered).
pub(crate) fn drop_effect_format() -> u32 {
    static ID: AtomicU32 = AtomicU32::new(0);
    cached_format(&ID, w!("Preferred DropEffect"))
}

fn cached_format(cache: &AtomicU32, name: PCWSTR) -> u32 {
    let cached = cache.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    // SAFETY: a static NUL-terminated name; registering an existing name returns its id.
    let id = unsafe { RegisterClipboardFormatW(name) };
    if id != 0 {
        cache.store(id, Ordering::Relaxed);
    }
    id
}

// ---------- The owner thread ----------

/// What a copy puts on the clipboard.
enum Content {
    /// The picture, and where its PNG goes once made.
    Image(Dib, ClipPng),
    Text(String),
    Files(Vec<PathBuf>),
}

/// Only callers that wait for an answer can give up a copy before placement.
/// They share one slot with the owner. Everyone else hands the contents over.
enum Payload {
    Direct(Content),
    Waiting(Arc<Mutex<Option<Content>>>),
}

impl Payload {
    fn claim(self) -> Option<Content> {
        match self {
            Self::Direct(content) => Some(content),
            Self::Waiting(slot) => lock(&slot).take(),
        }
    }
}

/// A copy waiting for the owner thread, and where its answer goes.
struct Request {
    content: Payload,
    ticket: ClipTicket,
    answer: Reply,
    /// When it was handed over.
    asked: Instant,
    /// Handing it over started the owner thread.
    started_owner: bool,
}

impl Request {
    /// Places this with `place` and answers, unless nobody waits for it any more.
    fn serve(
        self,
        place: impl FnOnce(Content, ClipTicket, &mut PlaceSteps) -> Result<(), ClipError>,
    ) {
        let Some(content) = self.content.claim() else {
            return;
        };
        let mut steps = PlaceSteps {
            started_owner: self.started_owner,
            wait_ms: ms_since(self.asked),
            ..PlaceSteps::default()
        };
        let result = if self.ticket.superseded() {
            Err(ClipError::Newer)
        } else {
            place(content, self.ticket, &mut steps)
        };
        self.answer.measured(result, steps);
    }
}

enum PngInput {
    Bitmap(Arc<Bitmap>),
    Rows(Arc<EditedPicture>),
}

impl PngInput {
    fn encode(&self, stop: Option<&AtomicBool>) -> Option<Vec<u8>> {
        match (self, stop) {
            (Self::Bitmap(b), Some(stop)) => encode_png_fast_atomic(b, stop),
            (Self::Bitmap(b), None) => encode_png_fast(b, || false),
            (Self::Rows(rows), Some(stop)) => rows.encode_png_fast_atomic(stop),
            (Self::Rows(rows), None) => rows.encode_png_fast(|| false),
        }
    }
}

struct LaterState {
    picture: Option<PngInput>,
    closed: bool,
    cancelled: bool,
}

/// One-shot sender for a picture delivered after its CF_DIBV5 block is already on the
/// clipboard ([`copy_dib_timed`]). Dropping it without sending wakes the waiting PNG worker.
pub struct PictureSender(Arc<(Mutex<LaterState>, Condvar)>);

impl PictureSender {
    /// Delivers `bitmap` to the waiting PNG worker unless the delayed PNG was already cancelled.
    pub fn send(self, bitmap: Arc<Bitmap>) {
        let mut s = lock(&self.0.0);
        if !s.cancelled {
            s.picture = Some(PngInput::Bitmap(bitmap));
        }
        s.closed = true;
        self.0.1.notify_all();
    }
}

impl Drop for PictureSender {
    fn drop(&mut self) {
        let mut s = lock(&self.0.0);
        if !s.closed {
            s.closed = true;
            self.0.1.notify_all();
        }
    }
}

/// Receiving half of [`picture_channel`]: wakeable on cancellation so a superseded delayed
/// copy never stalls the shared PNG worker thread for [`PICTURE_WAIT`].
pub struct PictureReceiver(Arc<(Mutex<LaterState>, Condvar)>);

impl PictureReceiver {
    /// An immediate copy starts with its pixels already in the same cancellable
    /// slot used for a picture that arrives after the DIB.
    fn new(picture: Option<PngInput>) -> Self {
        Self(Arc::new((
            Mutex::new(LaterState {
                closed: picture.is_some(),
                picture,
                cancelled: false,
            }),
            Condvar::new(),
        )))
    }

    /// Waits up to `timeout` for the picture, returning immediately on delivery, sender drop,
    /// or cancellation.
    fn recv_timeout(self, timeout: Duration) -> Option<PngInput> {
        let deadline = Instant::now() + timeout;
        let mut s = lock(&self.0.0);
        while s.picture.is_none() && !s.closed && !s.cancelled {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, _) = self
                .0
                .1
                .wait_timeout(s, rem)
                .unwrap_or_else(PoisonError::into_inner);
            s = guard;
        }
        // This was the only reader. PendingPng can keep its cancellation
        // handle for the life of the clipboard. Reject a late picture while
        // still holding the same lock as the sender.
        if s.cancelled || s.picture.is_none() {
            s.cancelled = true;
            None
        } else {
            s.picture.take()
        }
    }

    /// True once the sender has delivered a picture or been dropped.
    pub fn is_closed(&self) -> bool {
        lock(&self.0.0).closed
    }
}

/// Creates a wakeable one-shot channel for [`copy_dib_timed`].
pub fn picture_channel() -> (PictureSender, PictureReceiver) {
    let receiver = PictureReceiver::new(None);
    (PictureSender(Arc::clone(&receiver.0)), receiver)
}

/// A copied picture's CF_DIBV5.
enum Dib {
    /// Written from the picture on the owner thread, which also makes the PNG from it.
    Of(Arc<Bitmap>),
    /// A large edit, read directly into the block and the PNG.
    Rows(Arc<EditedPicture>),
    /// Written already; the picture for the PNG comes through the receiver.
    Made(DibBlock, PictureReceiver),
}

impl Dib {
    fn prepare(self) -> Result<(DibBlock, PngSource), ClipError> {
        Ok(match self {
            Self::Of(b) => (DibBlock::of(&b)?, PngSource::Ready(b)),
            Self::Rows(rows) => (DibBlock::of_rows(&rows)?, PngSource::Rows(rows)),
            Self::Made(block, picture) => (block, PngSource::Later(picture)),
        })
    }
}

/// The picture a PNG is made from.
enum PngSource {
    Ready(Arc<Bitmap>),
    Rows(Arc<EditedPicture>),
    /// Still on its way ([`copy_dib_timed`]); `None` if it never comes or is cancelled.
    Later(PictureReceiver),
}

/// How long a PNG waits for a picture still on its way ([`PngSource::Later`]). It comes a
/// few milliseconds after the clipboard's block; the limit only keeps a render (a paste, or
/// the session's end) from holding the clipboard open for ever when the UI thread that
/// sends it is stuck. Past it the clipboard keeps its CF_DIBV5 without a PNG.
const PICTURE_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(2)
};

/// What a copy's result is handed to.
type Answer = Box<dyn FnOnce(Result<(), ClipError>, PlaceSteps) + Send>;

/// Where a copy's result goes. Answers exactly once: a reply dropped unanswered (the owner
/// thread ended first) answers that the thread did not answer.
struct Reply(Option<Answer>);

impl Reply {
    fn give(self, result: Result<(), ClipError>) {
        self.measured(result, PlaceSteps::default());
    }

    fn measured(mut self, result: Result<(), ClipError>, steps: PlaceSteps) {
        if let Some(f) = self.0.take() {
            f(result, steps);
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f(
                Err(WinError::new("clipboard: owner thread did not answer", E_FAIL.0).into()),
                PlaceSteps::default(),
            );
        }
    }
}

/// The running owner thread.
struct Owner {
    /// The owner window, as a number so it can cross threads.
    hwnd: isize,
    requests: Sender<Request>,
    /// True between a successful wake and the end of its drain.
    awake: Arc<Mutex<bool>>,
    thread: JoinHandle<()>,
    /// A panic disconnects without sending the normal completion.
    ended: Receiver<CloseResult>,
}

struct Inbox {
    requests: Receiver<Request>,
    awake: Arc<Mutex<bool>>,
}

impl Inbox {
    /// The last empty check and clearing the wake are one step with respect to senders.
    /// Release the lock before serving a request, which can itself queue another copy.
    fn try_iter(&self) -> impl Iterator<Item = Request> + '_ {
        std::iter::from_fn(|| {
            let mut awake = lock(&self.awake);
            let request = self.requests.try_recv().ok();
            if request.is_none() {
                *awake = false;
            }
            request
        })
    }
}

/// Windows may take time to create the owner window. The lock protects only
/// handoff and ordering. Never wait for a thread or call a reply while holding it.
#[derive(Default)]
enum Service {
    #[default]
    Idle,
    Starting {
        requests: Vec<Request>,
        close: Vec<Sender<CloseResult>>,
    },
    Ready(Owner),
}

static OWNER: Mutex<Service> = Mutex::new(Service::Idle);

impl Service {
    /// Only the first caller starts the window. Later requests queue behind it.
    fn begin(&mut self) -> bool {
        if matches!(self, Self::Idle) || matches!(self, Self::Ready(o) if o.thread.is_finished()) {
            *self = Self::Starting {
                requests: Vec::new(),
                close: Vec::new(),
            };
            true
        } else {
            false
        }
    }
}

/// A PNG announced with delayed rendering and not yet handed over.
///
/// Dropping it (the clipboard was emptied, or a newer copy replaced it) tells its encoder to
/// stop: no encode of an older copy keeps running.
struct PendingPng {
    /// Set when the PNG is not wanted any more; the encoder checks it between bands of rows.
    stop: Arc<AtomicBool>,
    /// Dropping releases queued pixels immediately and wakes a worker waiting for them.
    cancel: Option<Arc<(Mutex<LaterState>, Condvar)>>,
    /// `None` only once [`PendingPng::bytes`] has taken it.
    job: Option<PngJob>,
}

enum PngJob {
    /// The pin already supplied the PNG that was decoded for the DIB.
    Ready(Arc<Vec<u8>>),
    /// Being encoded on the shared PNG worker thread; the worker drops the bitmap once done.
    Encoding(mpsc::Receiver<Option<Arc<Vec<u8>>>>),
    /// The worker could not be started: the picture is kept and encoded on request.
    NotStarted(PictureReceiver, ClipPng),
}

struct PngWork {
    source: PictureReceiver,
    stop: Arc<AtomicBool>,
    /// Gets the PNG too, for the copy's owner ([`copy_image_timed`]).
    shared: ClipPng,
    reply: mpsc::SyncSender<Option<Arc<Vec<u8>>>>,
}

/// Persistent lazy worker for delayed clipboard PNG encoding, eliminating per-copy OS thread
/// creation and teardown overhead.
fn png_worker() -> Option<&'static mpsc::Sender<PngWork>> {
    static WORKER: OnceLock<Option<mpsc::Sender<PngWork>>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<PngWork>();
            std::thread::Builder::new()
                .name("snip-png".into())
                .spawn(move || {
                    for job in rx {
                        let PngWork {
                            source,
                            stop,
                            shared,
                            reply,
                        } = job;
                        // A picture still on its way is waited for here, off the owner thread;
                        // skip waiting altogether if this job was already cancelled in the queue.
                        let source = if stop.load(Ordering::Acquire) {
                            None
                        } else {
                            source.recv_timeout(PICTURE_WAIT)
                        };
                        let png = if stop.load(Ordering::Acquire) {
                            None
                        } else if let Some(source) = &source {
                            // A panic in the encoder leaves the clipboard without its PNG;
                            // `catch_panic` also tells Core's crash handler that it is handled,
                            // so Core is not restarted for it.
                            snip_win::catch_panic(AssertUnwindSafe(|| source.encode(Some(&stop))))
                                .ok()
                                .flatten()
                                .map(Arc::new)
                        } else {
                            None
                        };
                        drop(source);
                        publish_png(png, &stop, &shared, reply);
                    }
                })
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}

/// Publishes a finished background PNG only if `stop` has not flipped in the meantime.
fn publish_png(
    png: Option<Arc<Vec<u8>>>,
    stop: &AtomicBool,
    shared: &ClipPng,
    reply: mpsc::SyncSender<Option<Arc<Vec<u8>>>>,
) {
    let png = if stop.load(Ordering::Acquire) {
        None
    } else {
        png
    };
    if let Some(png) = &png {
        shared.set(png);
    }
    let _ = reply.send(png);
}

impl PendingPng {
    /// Reuses a supplied PNG or starts encoding `source` in the background into `shared`.
    fn start(source: PngSource, shared: ClipPng) -> PendingPng {
        if let Some(png) = shared.get() {
            return PendingPng {
                stop: Arc::new(AtomicBool::new(false)),
                cancel: None,
                job: Some(PngJob::Ready(png)),
            };
        }
        Self::encode(source, shared, png_worker())
    }

    fn encode(source: PngSource, shared: ClipPng, worker: Option<&mpsc::Sender<PngWork>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        // The worker can still be encoding an older copy. Keep even a ready
        // bitmap within reach of cancellation until the worker takes it.
        let source = match source {
            PngSource::Ready(bitmap) => PictureReceiver::new(Some(PngInput::Bitmap(bitmap))),
            PngSource::Rows(rows) => PictureReceiver::new(Some(PngInput::Rows(rows))),
            PngSource::Later(rx) => rx,
        };
        let cancel = Some(Arc::clone(&source.0));
        let (reply, rx) = mpsc::sync_channel(1);
        let job = match worker {
            Some(tx) => match tx.send(PngWork {
                source,
                stop: Arc::clone(&stop),
                shared: shared.clone(),
                reply,
            }) {
                Ok(()) => PngJob::Encoding(rx),
                Err(mpsc::SendError(work)) => PngJob::NotStarted(work.source, shared),
            },
            None => PngJob::NotStarted(source, shared),
        };
        PendingPng {
            stop,
            cancel,
            job: Some(job),
        }
    }

    /// The PNG, waiting for its encoder; empty if it could not be made.
    fn bytes(mut self) -> Arc<Vec<u8>> {
        let png = match self.job.take() {
            Some(PngJob::Ready(png)) => Some(png),
            Some(PngJob::Encoding(rx)) => rx.recv().ok().flatten(),
            Some(PngJob::NotStarted(source, shared)) => {
                let png = source
                    .recv_timeout(PICTURE_WAIT)
                    .and_then(|picture| picture.encode(None))
                    .map(Arc::new);
                if let Some(png) = &png {
                    shared.set(png);
                }
                png
            }
            None => None,
        };
        png.unwrap_or_default()
    }
}

impl Drop for PendingPng {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(later) = &self.cancel {
            let mut s = lock(&later.0);
            s.cancelled = true;
            s.picture = None;
            later.1.notify_all();
        }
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
    send_asked(content, ClipTicket::now())
}

/// [`send`] for a copy asked for at `ticket`.
fn send_asked(content: Content, ticket: ClipTicket) -> Result<(), ClipError> {
    let (answer, answered) = mpsc::channel();
    let waiting = Arc::new(Mutex::new(Some(content)));
    hand_over(
        Payload::Waiting(Arc::clone(&waiting)),
        ticket,
        Reply(Some(Box::new(move |result, _| {
            let _ = answer.send(result);
        }))),
    );
    wait_for_reply(&waiting, || answered.recv_timeout(ANSWER_TIMEOUT).ok())
}

/// The answer to a copy, or an error on timeout: then the copy never comes, and a file
/// made for it may go. One being placed by then gets that time once more to say how it went;
/// after that nobody knows ([`ClipError::Unknown`]).
fn wait_for_reply(
    waiting: &Mutex<Option<Content>>,
    mut receive: impl FnMut() -> Option<Result<(), ClipError>>,
) -> Result<(), ClipError> {
    if let Some(result) = receive() {
        return result;
    }
    // If the slot is locked, the owner is already claiming it. Never block
    // a timeout on that thread. Otherwise free the contents here, however
    // long the old request stays in the queue.
    let unclaimed = waiting.try_lock().ok().and_then(|mut slot| slot.take());
    if unclaimed.is_some() {
        return Err(WinError::new("clipboard: owner thread did not answer", E_FAIL.0).into());
    }
    receive().unwrap_or(Err(ClipError::Unknown))
}

/// Hands `content` to the owner thread (starting it if needed) without waiting; `answer`
/// gets the result there, or here at once when it cannot be handed over.
fn hand_over(content: Payload, ticket: ClipTicket, answer: Reply) {
    let request = Request {
        content,
        ticket,
        answer,
        asked: Instant::now(),
        started_owner: false,
    };
    if enqueue_with(&OWNER, request, post) {
        // Cold copy before preload, or a previous owner ended. Keep startup and its
        // deadline off the caller's thread. No extra thread survives startup.
        let launch = std::thread::Builder::new()
            .name("snip-clipboard-start".into())
            .spawn(|| started(&OWNER, Owner::start(), post));
        if launch.is_err() {
            started(
                &OWNER,
                Err(WinError::new("clipboard: start the owner thread", E_FAIL.0)),
                post,
            );
        }
    }
}

/// Transfer a request. True makes this caller responsible for starting the owner.
fn enqueue_with(
    service: &Mutex<Service>,
    mut request: Request,
    post: impl FnOnce(isize, u32) -> Result<(), WinError>,
) -> bool {
    let mut slot = lock(service);
    request.started_owner = slot.begin();
    match &mut *slot {
        Service::Starting { requests, .. } => {
            let start = request.started_owner;
            requests.push(request);
            start
        }
        Service::Ready(running) => {
            let failed = running.submit([request], post);
            drop(slot);
            for (r, error) in failed {
                r.answer.give(Err(error.into()));
            }
            false
        }
        Service::Idle => unreachable!("begin changed an idle service to starting"),
    }
}

/// Publish the window after handing it every earlier request, in order. A close
/// during startup still renders delayed formats after those copies.
fn started(
    service: &Mutex<Service>,
    result: Result<Owner, WinError>,
    post: impl Fn(isize, u32) -> Result<(), WinError>,
) {
    let mut slot = lock(service);
    let Service::Starting { requests, close } = std::mem::take(&mut *slot) else {
        unreachable!("only the starter publishes the owner");
    };
    let notify = |result| {
        for done in &close {
            let _ = done.send(result);
        }
    };
    let running = match result {
        Ok(running) => running,
        Err(e) => {
            drop(slot);
            for r in requests {
                r.answer.give(Err(e.into()));
            }
            notify(CloseResult::Failed);
            return;
        }
    };
    let failed = if requests.is_empty() {
        Vec::new()
    } else {
        running.submit(requests, &post)
    };
    let finished = if close.is_empty() || !running.request_close(post) {
        *slot = Service::Ready(running);
        drop(slot);
        notify(CloseResult::Refused);
        None
    } else {
        drop(slot);
        Some(if running.thread.join().is_ok() {
            CloseResult::Finished
        } else {
            CloseResult::Failed
        })
    };
    // Callbacks can queue another request.
    for (r, error) in failed {
        r.answer.give(Err(error.into()));
    }
    if let Some(result) = finished {
        notify(result);
    }
}

impl Owner {
    /// Keep ownership under the service lock until a close is actually queued.
    fn request_close(&self, post: impl FnOnce(isize, u32) -> Result<(), WinError>) -> bool {
        if !self.thread.is_finished()
            && let Err(error) = post(self.hwnd, WM_CLOSE)
        {
            tracing::warn!("clipboard: could not close the owner: {error}");
            return false;
        }
        true
    }

    /// Post before enqueuing, under the same lock as the receiver's empty check.
    /// A failed post must never leave a request for a later wake to carry out.
    fn submit(
        &self,
        requests: impl IntoIterator<Item = Request>,
        post: impl FnOnce(isize, u32) -> Result<(), WinError>,
    ) -> Vec<(Request, WinError)> {
        let mut awake = lock(&self.awake);
        if !*awake {
            if let Err(error) = post(self.hwnd, WM_SNIP_REQUEST) {
                return requests.into_iter().map(|r| (r, error)).collect();
            }
            *awake = true;
        }
        let mut failed = Vec::new();
        for request in requests {
            if let Err(mpsc::SendError(r)) = self.requests.send(request) {
                failed.push((r, WinError::new("clipboard: owner thread gone", E_FAIL.0)));
            }
        }
        failed
    }

    fn start() -> Result<Owner, WinError> {
        Self::start_with(ANSWER_TIMEOUT, owner_thread)
    }

    fn start_with(
        timeout: Duration,
        run: impl FnOnce(&mpsc::SyncSender<Result<isize, WinError>>, &Inbox) + Send + 'static,
    ) -> Result<Owner, WinError> {
        let began = Instant::now();
        let (requests, incoming) = mpsc::channel();
        let awake = Arc::new(Mutex::new(false));
        let inbox = Inbox {
            requests: incoming,
            awake: Arc::clone(&awake),
        };
        // Rendezvous: the window joins its message loop only when the starter has
        // actually taken its address. No orphan owner if the deadline wins.
        let (ready, started) = mpsc::sync_channel::<Result<isize, WinError>>(0);
        let (running, ended) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("snip-clipboard".into())
            .spawn(move || {
                run(&ready, &inbox);
                // Answer any abandoned requests before reporting completion.
                drop(inbox);
                let _ = running.send(CloseResult::Finished);
            })
            .map_err(|_| WinError::new("clipboard: start the owner thread", E_FAIL.0))?;
        let hwnd = started
            .recv_timeout(timeout.saturating_sub(began.elapsed()))
            .map_err(|err| match err {
                mpsc::RecvTimeoutError::Timeout => {
                    WinError::new("clipboard: owner startup timed out", E_FAIL.0)
                }
                mpsc::RecvTimeoutError::Disconnected => {
                    WinError::new("clipboard: owner thread ended", E_FAIL.0)
                }
            })??;
        Ok(Owner {
            hwnd,
            requests,
            awake,
            thread,
            ended,
        })
    }
}

/// The owner thread: makes the window, reports it on `ready`, then serves `inbox` and the
/// window's messages until the window is destroyed.
fn owner_thread(ready: &mpsc::SyncSender<Result<isize, WinError>>, inbox: &Inbox) {
    let hwnd = match create_owner_window() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    if ready.send(Ok(hwnd.0 as isize)).is_err() {
        // SAFETY: this thread created the window. The starter timed out, so
        // nothing could be queued to it and no delayed format can be pending.
        let _ = unsafe { DestroyWindow(hwnd) };
        return;
    }
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid for each call; the loop ends on WM_QUIT (0) or an error (-1).
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if msg.message == WM_SNIP_REQUEST && msg.hwnd == hwnd {
            for request in inbox.try_iter() {
                request.serve(|content, ticket, steps| place(hwnd, content, ticket, steps));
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
    let class = snip_win::wide("snip_clipboard_owner");
    // SAFETY: The owner class always uses this static procedure and thread-local state.
    unsafe { snip_win::create_window(&class, Some(owner_proc), true) }
}

/// The clipboard format id of "PNG" (cached once registered).
pub(crate) fn png_format() -> u32 {
    static ID: AtomicU32 = AtomicU32::new(0);
    cached_format(&ID, w!("PNG"))
}

/// The owner window's procedure. Runs on the owner thread only.
unsafe extern "system" fn owner_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_RENDERFORMAT => {
            // The asking program has the clipboard open; place the data without opening it.
            if u32::try_from(wp.0).ok() == Some(png_format())
                && let Some(pending) = PENDING.take()
            {
                place_png(pending, "request");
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
fn place_png(pending: PendingPng, trigger: &'static str) {
    let start = Instant::now();
    let bytes = pending.bytes();
    let wait_ms = ms_since(start);
    if bytes.is_empty() {
        tracing::warn!(trigger, wait_ms, stage = "bytes", "png delivery failed");
        return;
    }
    match global_with(bytes.len(), |out| out.copy_from_slice(&bytes)) {
        Err(e) => tracing::warn!(
            trigger,
            wait_ms,
            stage = "allocate",
            code = e.code,
            "png delivery failed"
        ),
        Ok(memory) => {
            if let Err(e) = put(png_format(), memory) {
                tracing::warn!(
                    trigger,
                    wait_ms,
                    stage = "put",
                    code = e.code,
                    "png delivery failed"
                );
            }
        }
    }
}

/// Before the owner window is destroyed: places every delayed format, if we still own the
/// clipboard.
fn render_all(hwnd: HWND) {
    let Some(pending) = PENDING.take() else {
        return;
    };
    let Ok(_open) = open_clipboard(Some(hwnd)) else {
        tracing::warn!(trigger = "shutdown", stage = "open", "png delivery failed");
        return;
    };
    // SAFETY: the clipboard is open on this thread.
    if unsafe { GetClipboardOwner() }.ok() == Some(hwnd) {
        place_png(pending, "shutdown");
    }
}

/// Empties the clipboard, taking ownership, and places `content`, timing a picture's steps
/// into `steps`; [`ClipError::Newer`], and nothing touched, when something was copied after
/// `ticket`. Runs on the owner thread.
fn place(
    hwnd: HWND,
    content: Content,
    ticket: ClipTicket,
    steps: &mut PlaceSteps,
) -> Result<(), ClipError> {
    // Prepare the global memory block(s) before opening and emptying the clipboard so the
    // system-wide clipboard lock is held only for the fast metadata swap, and an allocation
    // failure never wipes what the user already had on the clipboard.
    match content {
        Content::Image(dib, shared) => {
            let (block, source) = dib.prepare()?;
            let memory = block.into_global();
            let t = Instant::now();
            let open = open_clipboard(Some(hwnd));
            steps.open_ms = ms_since(t);
            if open.is_err() {
                steps.open_retries = RETRY_GAPS.len() as u32;
            }
            let open = open?;
            steps.open_retries = open.retries;
            steps.other_owner = ticket.check(hwnd)?;
            let t = Instant::now();
            // SAFETY: the clipboard is open on this thread with our window. Emptying it sends us
            // WM_DESTROYCLIPBOARD, which drops an older pending PNG.
            unsafe { EmptyClipboard() }.map_err(|e| win("EmptyClipboard", &e))?;
            ticket.placed();
            steps.empty_ms = ms_since(t);
            let t = Instant::now();
            put(u32::from(CF_DIBV5.0), memory)?;
            steps.dib_placed = true;
            put_delayed(png_format())?;
            steps.set_ms = ms_since(t);
            // Release the clipboard before spawning the background PNG encoder so pasting
            // programs see the bitmap immediately; `WM_RENDERFORMAT` runs on this same thread's
            // message loop after `place` returns.
            let t = Instant::now();
            drop(open);
            steps.close_ms = ms_since(t);
            let t = Instant::now();
            PENDING.set(Some(PendingPng::start(source, shared)));
            steps.png_ms = ms_since(t);
        }
        Content::Text(s) => {
            let bytes = (s.encode_utf16().count() + 1) * 2;
            let memory = global_with(bytes, |out| {
                for (pair, unit) in out
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(s.encode_utf16().chain([0]))
                {
                    *pair = unit.to_le_bytes();
                }
            })?;
            let _open = open_clipboard(Some(hwnd))?;
            ticket.check(hwnd)?;
            // SAFETY: the clipboard is open on this thread with our window.
            unsafe { EmptyClipboard() }.map_err(|e| win("EmptyClipboard", &e))?;
            ticket.placed();
            put(u32::from(CF_UNICODETEXT.0), memory)?;
        }
        Content::Files(paths) => {
            let list = drop_files_block(&paths);
            let files = global_with(list.len(), |out| out.copy_from_slice(&list))?;
            let effect_bytes = DROPEFFECT_COPY.0.to_le_bytes();
            let effect = global_with(effect_bytes.len(), |out| out.copy_from_slice(&effect_bytes))?;
            let _open = open_clipboard(Some(hwnd))?;
            ticket.check(hwnd)?;
            // SAFETY: the clipboard is open on this thread with our window.
            unsafe { EmptyClipboard() }.map_err(|e| win("EmptyClipboard", &e))?;
            ticket.placed();
            put(u32::from(CF_HDROP.0), files)?;
            // The files are on the clipboard from here: a paste copies them without it too.
            if let Err(e) = put(drop_effect_format(), effect) {
                tracing::warn!("clipboard: files placed without their drop effect: {e}");
            }
        }
    }
    Ok(())
}

// ---------- Clipboard calls ----------

/// The clipboard, open on this thread until dropped.
struct Opened {
    /// Attempts that found it busy first.
    retries: u32,
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: an `Opened` exists only after OpenClipboard succeeded on this thread.
        let _ = unsafe { CloseClipboard() };
    }
}

fn open_failure(code: windows::core::HRESULT) -> ClipError {
    use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_BUSY};
    if code == E_ACCESSDENIED || code == ERROR_BUSY.to_hresult() {
        ClipError::Busy
    } else {
        ClipError::Win(WinError::new("OpenClipboard", code.0))
    }
}

/// Opens the clipboard for `owner`, retrying a busy one after each of [`RETRY_GAPS`].
fn open_clipboard(owner: Option<HWND>) -> Result<Opened, ClipError> {
    let mut retries = 0;
    loop {
        // SAFETY: `owner` is our own window or none.
        let Err(error) = (unsafe { OpenClipboard(owner) }) else {
            return Ok(Opened { retries });
        };
        let Some(gap) = RETRY_GAPS.get(retries as usize) else {
            return Err(open_failure(error.code()));
        };
        std::thread::sleep(*gap);
        retries += 1;
    }
}

/// Every block is handed to Rust as a byte slice before its caller writes it.
/// GHND requests movable, zero-initialized storage. Even an empty slice needs
/// a non-null data pointer from GlobalLock.
fn global_layout(len: usize) -> Result<(GLOBAL_ALLOC_FLAGS, usize), WinError> {
    if len > isize::MAX as usize {
        return Err(WinError::new("clipboard: block too large", E_INVALIDARG.0));
    }
    Ok((GHND, len.max(1)))
}

/// A movable global memory block freed on drop unless handed to the clipboard via [`put`].
pub(crate) struct OwnedGlobal(HGLOBAL);

impl Drop for OwnedGlobal {
    fn drop(&mut self) {
        // SAFETY: `OwnedGlobal` owns this block until `into_raw` releases ownership.
        let _ = unsafe { GlobalFree(Some(self.0)) };
    }
}

impl OwnedGlobal {
    /// The block, still owned.
    pub(crate) fn raw(&self) -> HGLOBAL {
        self.0
    }

    pub(crate) fn into_raw(self) -> HGLOBAL {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

/// The lock is held while a slice can refer to this allocation.
struct LockedGlobal {
    memory: OwnedGlobal,
    data: *mut u8,
    len: usize,
}

impl LockedGlobal {
    fn new(len: usize) -> Result<Self, WinError> {
        let (flags, capacity) = global_layout(len)?;
        // SAFETY: the movable allocation is freed by its owner until transferred.
        let memory = OwnedGlobal(
            unsafe { GlobalAlloc(flags, capacity) }.map_err(|e| win("GlobalAlloc", &e))?,
        );
        // SAFETY: `memory` was just allocated and is not locked.
        let data = unsafe { GlobalLock(memory.0) }.cast::<u8>();
        if data.is_null() {
            return Err(win("GlobalLock", &windows::core::Error::from_thread()));
        }
        Ok(Self { memory, data, len })
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: the lock covers the slice's lifetime. The allocation holds
        // at least `len` initialized bytes. Only this value refers to them.
        unsafe { std::slice::from_raw_parts_mut(self.data, self.len) }
    }

    fn unlock(self) -> OwnedGlobal {
        let raw = self.memory.0;
        std::mem::forget(self);
        // SAFETY: matches the lock in `new`. It reports a "failure" with no error code when
        // the lock count reaches zero, which is the expected case.
        let _ = unsafe { GlobalUnlock(raw) };
        OwnedGlobal(raw)
    }
}

impl Drop for LockedGlobal {
    fn drop(&mut self) {
        // SAFETY: matches the lock in `new`. Then `memory` frees the block.
        let _ = unsafe { GlobalUnlock(self.memory.0) };
    }
}

/// Movable global memory of `len` bytes, filled by `fill`, as SetClipboardData wants it.
pub(crate) fn global_with(
    len: usize,
    fill: impl FnOnce(&mut [u8]),
) -> Result<OwnedGlobal, WinError> {
    let mut memory = LockedGlobal::new(len)?;
    fill(memory.bytes());
    Ok(memory.unlock())
}

/// SetClipboardData with `memory`; frees it if the clipboard did not take it.
fn put(format: u32, memory: OwnedGlobal) -> Result<(), WinError> {
    let raw = memory.0;
    // SAFETY: the clipboard is open on this thread (or we are answering WM_RENDERFORMAT), and
    // `raw` is an unlocked movable block. On success the system owns it; on failure `memory`
    // drops and frees it.
    unsafe { SetClipboardData(format, Some(HANDLE(raw.0))) }
        .map_err(|e| win("SetClipboardData", &e))?;
    let _ = memory.into_raw();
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

/// Borrow one clipboard block while decoding it. A 4K DIB would otherwise need a
/// second 32 MiB allocation just to hold the input.
struct LockedBytes<'a> {
    _open: &'a Opened,
    memory: HGLOBAL,
    bytes: *const [u8],
}

impl Opened {
    fn read_format(&self, format: u32) -> Result<Option<LockedBytes<'_>>, PasteFailure> {
        if let Some(bytes) = self.bytes(format) {
            return Ok(Some(bytes));
        }
        // SAFETY: only query the format we just failed to obtain. No rendering.
        if unsafe { IsClipboardFormatAvailable(format) }.is_ok() {
            Err(PasteFailure::Read)
        } else {
            Ok(None)
        }
    }

    fn bytes(&self, format: u32) -> Option<LockedBytes<'_>> {
        // SAFETY: the clipboard is open and owns the block. The guard borrows this
        // Opened and keeps the block locked for every read through AsRef.
        unsafe {
            let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
            let data = GlobalLock(memory).cast::<u8>();
            if data.is_null() {
                return None;
            }
            Some(LockedBytes {
                _open: self,
                memory,
                bytes: std::ptr::slice_from_raw_parts(data, GlobalSize(memory)),
            })
        }
    }
}

impl AsRef<[u8]> for LockedBytes<'_> {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: the successful lock covers GlobalSize bytes until the guard drops.
        unsafe { &*self.bytes }
    }
}

impl Drop for LockedBytes<'_> {
    fn drop(&mut self) {
        // SAFETY: one successful GlobalLock, and the clipboard is still open.
        let _ = unsafe { GlobalUnlock(self.memory) };
    }
}

// ---------- CF_DIBV5 ----------

/// Size of BITMAPV5HEADER.
const V5_HEADER: usize = 124;
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
/// `LCS_sRGB`: the colours are sRGB.
const LCS_SRGB: u32 = 0x7352_4742;
const PROFILE_LINKED: u32 = u32::from_be_bytes(*b"LINK");
const PROFILE_EMBEDDED: u32 = u32::from_be_bytes(*b"MBED");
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

/// A picture's CF_DIBV5 in the movable memory the clipboard takes, made before the clipboard
/// is opened. [`DibBlock::new`] writes the header and leaves the pixel rows to the caller, on
/// any thread; [`copy_dib_timed`] places it.
pub struct DibBlock(LockedGlobal);

// SAFETY: the block is plain memory this value alone refers to; a lock count is not tied to
// a thread.
unsafe impl Send for DibBlock {}

impl DibBlock {
    /// A block for a picture of `size`, its header written, its pixel rows zeroed
    /// for the caller to fill ([`DibBlock::pixels_mut`]).
    pub fn new(size: Size) -> Result<DibBlock, ClipError> {
        if size.w == 0 || size.h == 0 {
            return Err(WinError::new("copy_image: empty bitmap", E_INVALIDARG.0).into());
        }
        let len = dibv5_len(size)
            .ok_or_else(|| WinError::new("copy_image: bitmap too large", E_INVALIDARG.0))?;
        let mut block = DibBlock(LockedGlobal::new(len)?);
        write_dibv5_header(size, block.bytes());
        Ok(block)
    }

    /// The CF_DIBV5 of `b`, as a copy of it places it.
    pub fn of(b: &Bitmap) -> Result<DibBlock, ClipError> {
        if !is_valid(b) {
            return Err(
                WinError::new("copy_image: empty or malformed bitmap", E_INVALIDARG.0).into(),
            );
        }
        let mut block = DibBlock::new(b.size)?;
        if !write_dibv5_pixels(b, block.pixels_mut()) {
            return Err(WinError::new("copy_image: the bitmap was not written", E_FAIL.0).into());
        }
        Ok(block)
    }

    /// As for a full bitmap, write the bottom row first. The crop and
    /// replacement bands were validated by [`EditedPicture::new`].
    fn of_rows(rows: &EditedPicture) -> Result<DibBlock, ClipError> {
        let size = rows.size();
        let stride = size.w as usize * 4;
        let mut block = Self::new(size)?;
        if !write_bands(
            block.pixels_mut(),
            stride,
            SPLIT_ROWS,
            false,
            |band, first| {
                let last = size.h as usize - first - 1;
                for (i, dst) in band.chunks_exact_mut(stride).enumerate() {
                    copy_row_straight(rows.row(last - i), dst);
                }
            },
        ) {
            return Err(WinError::new("copy_image: the bitmap was not written", E_FAIL.0).into());
        }
        Ok(block)
    }

    /// The pixel rows: bottom-up, `4 * w` bytes each, BGRA with straight alpha.
    pub fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.bytes()[V5_HEADER..]
    }

    fn bytes(&mut self) -> &mut [u8] {
        self.0.bytes()
    }

    /// Unlocked, for SetClipboardData.
    fn into_global(self) -> OwnedGlobal {
        self.0.unlock()
    }
}

/// The BITMAPV5HEADER of a CF_DIBV5 of `size`, at the start of `out`.
fn write_dibv5_header(size: Size, out: &mut [u8]) {
    let (w, h) = (size.w, size.h);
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
    let header = &mut out[..V5_HEADER];
    for (slot, field) in header.as_chunks_mut::<4>().0.iter_mut().zip(fields) {
        *slot = field.to_le_bytes();
    }
}

/// From this many bytes on, [`write_dibv5_pixels`] shares the rows with the copy helpers.
const SPLIT_MIN: usize = 1 << 20;
/// Rows each of its tasks writes.
const SPLIT_ROWS: usize = 64;

/// The pixel rows of `b` as a CF_DIBV5 has them: bottom-up, straight alpha. A large picture
/// is shared with the copy helpers ([`snip_win::split`]): the copy into the block's fresh
/// memory is bound by its page faults, which they take in parallel. `false` if a part of it
/// failed (a panic), leaving rows unwritten.
fn write_dibv5_pixels(b: &Bitmap, pixels: &mut [u8]) -> bool {
    let stride = b.size.w as usize * 4;
    let rows = |dst: &mut [u8], first: usize| {
        for (dst, src) in dst
            .chunks_exact_mut(stride)
            .zip(b.bgra.chunks_exact(stride).rev().skip(first))
        {
            copy_row_straight(src, dst);
        }
    };
    write_bands(pixels, stride, SPLIT_ROWS, false, rows)
}

pub(crate) fn write_bands(
    pixels: &mut [u8],
    stride: usize,
    band_rows: usize,
    redo: bool,
    rows: impl Fn(&mut [u8], usize) + Sync,
) -> bool {
    if !redo && pixels.len() < SPLIT_MIN {
        rows(pixels, 0);
        return true;
    }
    let whole = snip_win::split_bands(pixels, stride, band_rows, &rows);
    if !whole && redo {
        // A task may have left its band unwritten. Repeat the conversion or surface the panic.
        rows(pixels, 0);
        return true;
    }
    whole
}

/// Copies one premultiplied BGRA row into `dst` as straight-alpha BGRA in a single pass:
/// opaque runs copy directly, fully transparent runs zero directly, and only mixed blocks
/// unpremultiply pixel by pixel.
pub(crate) fn copy_row_straight(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { crate::encode::straight_avx2::<false>(src, dst) };
            return;
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: runtime-checked SSSE3 support above.
            unsafe { crate::encode::straight_ssse3::<false>(src, dst) };
            return;
        }
    }
    copy_row_straight_scalar(src, dst);
}

fn copy_row_straight_scalar(src: &[u8], dst: &mut [u8]) {
    const ALPHA_MASK: u64 = 0xFF00_0000_FF00_0000;
    let (s8, s_rem) = src.as_chunks::<8>();
    let (d8, d_rem) = dst.as_chunks_mut::<8>();
    for (d, s) in d8.iter_mut().zip(s8) {
        let alphas = u64::from_le_bytes(*s) & ALPHA_MASK;
        if alphas == ALPHA_MASK {
            *d = *s;
        } else if alphas == 0 {
            *d = [0; 8];
        } else {
            crate::encode::straight_exact::<false>(s, d);
        }
    }
    crate::encode::straight_exact::<false>(s_rem, d_rem);
}

/// True when any BGRA pixel in `data` has a non-zero alpha byte.
fn has_any_alpha(data: &[u8]) -> bool {
    const ALPHA_MASK: u64 = 0xFF00_0000_FF00_0000;
    data.chunks(2048).any(|chunk| {
        let (pairs, rem) = chunk.as_chunks::<8>();
        let mut acc = 0u64;
        for pair in pairs {
            acc |= u64::from_le_bytes(*pair);
        }
        (acc & ALPHA_MASK) != 0 || rem.as_chunks::<4>().0.iter().any(|p| p[3] != 0)
    })
}

/// Copies a 32-bit BGRA row into `dst`, forcing every alpha byte to 255.
fn copy_row_opaque(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { copy_row_opaque_avx2(src, dst) };
            return;
        }
        if std::arch::is_x86_feature_detected!("sse2") {
            // SAFETY: runtime-checked SSE2 support above.
            unsafe { copy_row_opaque_sse2(src, dst) };
            return;
        }
    }
    copy_row_opaque_scalar(src, dst);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_row_opaque_avx2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_or_si256, _mm256_set1_epi32, _mm256_storeu_si256,
    };

    let blocks = src.len().min(dst.len()) / 32;
    let alpha_ff = _mm256_set1_epi32(0xff00_0000u32 as i32);
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    for k in 0..blocks {
        let off = k * 32;
        // SAFETY: `k < blocks` ensures `off + 32 <= src.len().min(dst.len())`.
        unsafe {
            let v = _mm256_loadu_si256(src_ptr.add(off).cast::<__m256i>());
            _mm256_storeu_si256(
                dst_ptr.add(off).cast::<__m256i>(),
                _mm256_or_si256(v, alpha_ff),
            );
        }
    }
    copy_row_opaque_scalar(&src[blocks * 32..], &mut dst[blocks * 32..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn copy_row_opaque_sse2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_storeu_si128,
    };

    let blocks = src.len().min(dst.len()) / 16;
    let alpha_ff = _mm_set1_epi32(0xff00_0000u32 as i32);
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    for k in 0..blocks {
        let off = k * 16;
        // SAFETY: `k < blocks` ensures `off + 16 <= src.len().min(dst.len())`.
        unsafe {
            let v = _mm_loadu_si128(src_ptr.add(off).cast::<__m128i>());
            _mm_storeu_si128(
                dst_ptr.add(off).cast::<__m128i>(),
                _mm_or_si128(v, alpha_ff),
            );
        }
    }
    copy_row_opaque_scalar(&src[blocks * 16..], &mut dst[blocks * 16..]);
}

fn copy_row_opaque_scalar(src: &[u8], dst: &mut [u8]) {
    for (to, &[b, g, r, _]) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0)
    {
        *to = [b, g, r, 255];
    }
}

/// Copies a straight-alpha BGRA row into `dst` as premultiplied BGRA in a single pass.
fn copy_row_premultiplied(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe {
                crate::encode::premultiply_avx2::<false>(
                    src.as_ptr(),
                    dst.as_mut_ptr(),
                    src.len().min(dst.len()),
                )
            };
            return;
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: runtime-checked SSSE3 support above.
            unsafe {
                crate::encode::premultiply_ssse3::<false>(
                    src.as_ptr(),
                    dst.as_mut_ptr(),
                    src.len().min(dst.len()),
                )
            };
            return;
        }
    }
    copy_row_premultiplied_scalar(src, dst);
}

/// Expands a 24-bit BGR row into opaque 32-bit BGRA (`dst.len() == pixels * 4`, `src.len() >= pixels * 3`).
fn bgr_to_bgra_opaque(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("ssse3") {
        // SAFETY: runtime-checked SSSE3 support above.
        unsafe { bgr_to_bgra_opaque_ssse3(src, dst) };
        return;
    }
    bgr_to_bgra_opaque_scalar(src, dst);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn bgr_to_bgra_opaque_ssse3(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_loadu_si128, _mm_or_si128, _mm_set1_epi32, _mm_setr_epi8, _mm_shuffle_epi8,
        _mm_storeu_si128,
    };

    // `_mm_loadu_si128` reads 16 bytes at `k * 12`, so keep `k * 12 + 16 <= src.len()`.
    let quads = if src.len() >= 16 && dst.len() >= 16 {
        ((src.len() - 16) / 12 + 1).min(dst.len() / 16)
    } else {
        0
    };
    let shuf = _mm_setr_epi8(0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8, -1, 9, 10, 11, -1);
    let alpha_ff = _mm_set1_epi32(0xff00_0000u32 as i32);
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    for k in 0..quads {
        // SAFETY: `k < quads` guarantees `k * 12 + 16 <= src.len()` and `k * 16 + 16 <= dst.len()`.
        unsafe {
            let v = _mm_loadu_si128(src_ptr.add(k * 12).cast::<__m128i>());
            let bgra = _mm_or_si128(_mm_shuffle_epi8(v, shuf), alpha_ff);
            _mm_storeu_si128(dst_ptr.add(k * 16).cast::<__m128i>(), bgra);
        }
    }
    bgr_to_bgra_opaque_scalar(&src[quads * 12..], &mut dst[quads * 16..]);
}

fn bgr_to_bgra_opaque_scalar(src: &[u8], dst: &mut [u8]) {
    for (to, &[pb, pg, pr]) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<3>().0)
    {
        *to = [pb, pg, pr, 255];
    }
}

fn read_u32(b: &[u8], at: usize) -> Option<u32> {
    let bytes = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// A packed 32-bit or 24-bit DIB (CF_DIB or CF_DIBV5 contents, BGR(A) byte order) as a
/// premultiplied bitmap. Alpha is straight; a 32-bit BI_RGB DIB whose alpha bytes are all 0
/// is opaque, as is every 24-bit one.
fn decode_dib(b: &[u8]) -> Option<Bitmap> {
    let header = read_u32(b, 0)? as usize;
    // In a packed DIB a named or embedded colour profile follows the pixels.
    // It cannot make room for a missing row or an extra set of colour masks.
    let b = if header == V5_HEADER
        && matches!(read_u32(b, 56)?, PROFILE_LINKED | PROFILE_EMBEDDED)
        && read_u32(b, 116)? != 0
    {
        let start = read_u32(b, 112)? as usize;
        &b[..b.len().min(start)]
    } else {
        b
    };
    if ![40, 52, 56, 108, 124].contains(&header) {
        return None;
    }
    let w = u32::try_from(read_u32(b, 4)? as i32).ok()?;
    let height = read_u32(b, 8)? as i32;
    let bits = read_u32(b, 12)? >> 16;
    let compression = read_u32(b, 16)?;
    let colours = read_u32(b, 32)? as usize;
    let h = height.unsigned_abs();
    if !pastable(w, h) {
        return None;
    }
    let mut offset = header.checked_add(colours.checked_mul(4)?)?;
    match bits {
        24 if compression == BI_RGB => return decode_dib24(b, offset, Size { w, h }, height < 0),
        32 => {}
        _ => return None,
    }
    let stride = (w as usize).checked_mul(4)?;
    let len = stride.checked_mul(h as usize)?;
    let mut has_alpha_mask = false;
    match compression {
        BI_RGB => {}
        BI_BITFIELDS => {
            // Right after the 40-byte header, or inside a larger one at the same place.
            let masks = [read_u32(b, 40)?, read_u32(b, 44)?, read_u32(b, 48)?];
            if masks != [RED_MASK, GREEN_MASK, BLUE_MASK] {
                return None;
            }
            if header == 40 {
                offset = offset.checked_add(12)?;
            } else {
                if header >= 56 && read_u32(b, 52) == Some(ALPHA_MASK) {
                    has_alpha_mask = true;
                }
                // Windows makes a CF_DIBV5 from a CF_DIB with BI_BITFIELDS by widening the
                // header and copying the rest as it is, the masks after the 40-byte header
                // included: skip them when they are there and the block has room for them.
                let after = [header, header + 4, header + 8].map(|at| read_u32(b, at));
                // Allow for the colour table too. Its first three colours can
                // be red, green and blue, byte for byte the same as the masks.
                let with_masks = offset.checked_add(12)?;
                if with_masks.checked_add(len)? <= b.len() && after == masks.map(Some) {
                    offset = with_masks;
                }
            }
        }
        _ => return None,
    }
    let data = b.get(offset..)?.get(..len)?;
    let alpha_used = has_alpha_mask || has_any_alpha(data);
    let mut bgra = vec![0; data.len()];
    let top_down = height < 0;
    let convert_band = |band: &mut [u8], first_y: usize| {
        for (i, dst) in band.chunks_exact_mut(stride).enumerate() {
            let y = first_y + i;
            let from = if top_down { y } else { h as usize - 1 - y } * stride;
            let row = &data[from..from + stride];
            if !alpha_used {
                copy_row_opaque(row, dst);
            } else {
                copy_row_premultiplied(row, dst);
            }
        }
    };
    if data.len() < SPLIT_MIN || h as usize <= SPLIT_ROWS {
        convert_band(&mut bgra, 0);
    } else {
        write_bands(&mut bgra, stride, SPLIT_ROWS, true, convert_band);
    }
    Some(Bitmap {
        size: Size { w, h },
        bgra,
    })
}

/// A packed 24-bit BI_RGB DIB (rows padded to four bytes) as an opaque bitmap.
fn decode_dib24(b: &[u8], offset: usize, Size { w, h }: Size, top_down: bool) -> Option<Bitmap> {
    let row = (w as usize).checked_mul(3)?;
    let stride = row.checked_add(3)? & !3;
    let data = b.get(offset..)?.get(..stride.checked_mul(h as usize)?)?;
    let dst_stride = (w as usize) * 4;
    let mut bgra = vec![0u8; dst_stride * (h as usize)];
    let convert_band = |band: &mut [u8], first_y: usize| {
        for (i, dst) in band.chunks_exact_mut(dst_stride).enumerate() {
            let y = first_y + i;
            let from = if top_down { y } else { h as usize - 1 - y } * stride;
            bgr_to_bgra_opaque(&data[from..from + row], dst);
        }
    };
    if bgra.len() < SPLIT_MIN || h as usize <= SPLIT_ROWS {
        convert_band(&mut bgra, 0);
    } else {
        write_bands(&mut bgra, dst_stride, SPLIT_ROWS, true, convert_band);
    }
    Some(Bitmap {
        size: Size { w, h },
        bgra,
    })
}

#[cfg(test)]
mod tests;
