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
    E_FAIL, E_INVALIDARG, ERROR_CLASS_ALREADY_EXISTS, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM,
    LRESULT, SetLastError, WIN32_ERROR, WPARAM,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardOwner,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GHND, GLOBAL_ALLOC_FLAGS, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE,
    MSG, PostMessageW, PostQuitMessage, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_DESTROYCLIPBOARD, WM_RENDERALLFORMATS,
    WM_RENDERFORMAT, WNDCLASSW,
};
use windows::core::w;

use crate::encode::{
    UNPREMUL_RECIP, decode_pasted_png, decode_png, encode_png_fast, encode_png_fast_atomic,
    is_valid, pastable, premultiply, unpremultiply,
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

/// The waits before each retry to open a busy clipboard. A program that has it open (a
/// clipboard manager or a browser reading the last copy) mostly closes it within a
/// millisecond, so the first retries come soon; then the waits grow, to about 100 ms in all
/// as before. A single 20 ms wait used to cost a copy that found it busy 20 ms.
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
/// `done` gets the result as [`copy_image`] would return it, exactly once, on the clipboard's
/// thread right after the bitmap is placed (or on this thread if `b` cannot be handed over).
/// Copies are placed in the order they were asked for.
///
/// The returned [`ClipPng`] gets the clipboard's PNG of `b` once its background encode is
/// done, so it can serve elsewhere without a second encode.
pub fn copy_image_then(
    b: Arc<Bitmap>,
    done: impl FnOnce(Result<(), ClipError>) + Send + 'static,
) -> ClipPng {
    copy_image_timed(b, ClipTicket::now(), move |result, _| done(result))
}

/// Like [`copy_image_then`] for a copy asked for at `ticket`, delivering this request's
/// measurements alongside its result.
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

/// [`copy_image_then`] for a picture whose CF_DIBV5 was written straight from where its
/// pixels were ([`DibBlock::new`]), before the picture itself is in: `block` is placed at
/// once, and the PNG is made from the picture `picture` brings once it comes (none if its
/// sender goes first). `done` and the order of copies are as [`copy_image_then`] has them.
pub fn copy_dib_then(
    block: DibBlock,
    picture: PictureReceiver,
    done: impl FnOnce(Result<(), ClipError>) + Send + 'static,
) -> ClipPng {
    copy_dib_timed(block, picture, ClipTicket::now(), move |result, _| {
        done(result);
    })
}

/// Like [`copy_dib_then`] for a copy asked for at `ticket`, delivering this request's
/// measurements alongside its result.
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
pub fn copy_files(paths: &[PathBuf]) -> Result<(), ClipError> {
    copy_files_asked(paths, ClipTicket::now())
}

/// [`copy_files`] for a copy asked for at `ticket`.
pub fn copy_files_asked(paths: &[PathBuf], ticket: ClipTicket) -> Result<(), ClipError> {
    if paths.is_empty() {
        return Err(WinError::new("copy_files: no paths", E_INVALIDARG.0).into());
    }
    send_asked(Content::Files(paths.to_vec()), ticket)
}

/// Like [`copy_files`] for one file, without waiting: `done` is called with the outcome, on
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
    flush_owner(|| close_owner(&OWNER))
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
    close_owner(&OWNER).is_none_or(|closing| closing.within(limit.saturating_sub(at.elapsed())))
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
fn close_owner(service: &Mutex<Service>) -> Option<Closing> {
    close_owner_with(service, post)
}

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

/// The picture on the clipboard as a premultiplied bitmap, for "Pin from clipboard": its
/// "PNG" when there is one (it keeps transparency exactly), else its CF_DIBV5, else its
/// CF_DIB (Windows makes these from a CF_BITMAP). `None` if the clipboard cannot be opened
/// or holds no picture this reads. It may wait for another program to render a delayed
/// format, and decodes the whole picture: call it off the UI thread.
pub fn paste_image() -> Option<Bitmap> {
    paste_result().ok().map(|(b, _)| b)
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

/// Read lazily, preserving the original PNG, DIBV5 and DIB preference.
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

#[cfg(test)]
fn picture_of<B: AsRef<[u8]>>(
    png: impl FnOnce() -> Option<B>,
    dibv5: impl FnOnce() -> Option<B>,
    dib: impl FnOnce() -> Option<B>,
) -> Option<Bitmap> {
    read_picture(|| Ok(png()), || Ok(dibv5()), || Ok(dib()))
        .ok()
        .map(|(b, _)| b)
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
    let cached = ID.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    // SAFETY: a static NUL-terminated name; registering an existing name returns its id.
    let id = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
    if id != 0 {
        ID.store(id, Ordering::Relaxed);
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
/// clipboard ([`copy_dib_then`]). Dropping it without sending wakes the waiting PNG worker.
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
            if rem.is_zero() {
                break;
            }
            let (guard, wait) = self
                .0
                .1
                .wait_timeout(s, rem)
                .unwrap_or_else(PoisonError::into_inner);
            s = guard;
            if wait.timed_out() {
                break;
            }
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

/// Creates a wakeable one-shot channel for [`copy_dib_then`].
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
    /// Still on its way ([`copy_dib_then`]); `None` if it never comes or is cancelled.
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
    /// Gets the PNG too, for the copy's owner ([`copy_image_then`]).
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
    wait_for_answer(&answered, &waiting, ANSWER_TIMEOUT)
}

/// The answer to a copy, or an error after `timeout`: then the copy never comes, and a file
/// made for it may go. One being placed by then gets that time once more to say how it went;
/// after that nobody knows ([`ClipError::Unknown`]).
fn wait_for_answer(
    answered: &Receiver<Result<(), ClipError>>,
    waiting: &Mutex<Option<Content>>,
    timeout: Duration,
) -> Result<(), ClipError> {
    wait_for_reply(waiting, || answered.recv_timeout(timeout).ok())
}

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
    if enqueue(&OWNER, request) {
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
fn enqueue(service: &Mutex<Service>, request: Request) -> bool {
    enqueue_with(service, request, post)
}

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

/// The clipboard format id of "PNG" (cached once registered).
pub(crate) fn png_format() -> u32 {
    static ID: AtomicU32 = AtomicU32::new(0);
    let cached = ID.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    // SAFETY: a static NUL-terminated name; registering an existing name returns its id.
    let id = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if id != 0 {
        ID.store(id, Ordering::Relaxed);
    }
    id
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
            let bytes = s
                .encode_utf16()
                .count()
                .checked_add(1)
                .and_then(|n| n.checked_mul(2))
                .ok_or_else(|| WinError::new("copy_text: text too large", E_INVALIDARG.0))?;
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
/// any thread; [`copy_dib_then`] places it.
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
        if !write_bands(block.pixels_mut(), stride, |band, first| {
            let last = size.h as usize - first - 1;
            for (i, dst) in band.chunks_exact_mut(stride).enumerate() {
                copy_row_straight(rows.row(last - i), dst);
            }
        }) {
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

/// Writes `b` as a CF_DIBV5: BITMAPV5HEADER, 32-bit BI_BITFIELDS with an alpha mask, sRGB,
/// bottom-up rows, straight alpha. `out` is [`dibv5_len`] bytes long.
#[cfg(test)]
fn write_dibv5(b: &Bitmap, out: &mut [u8]) {
    write_dibv5_header(b.size, out);
    assert!(write_dibv5_pixels(b, &mut out[V5_HEADER..]));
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
    let len = V5_HEADER.min(out.len());
    let header = &mut out[..len];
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
    if stride == 0 {
        return true;
    }
    let rows = |dst: &mut [u8], first: usize| {
        for (dst, src) in dst
            .chunks_exact_mut(stride)
            .zip(b.bgra.chunks_exact(stride).rev().skip(first))
        {
            copy_row_straight(src, dst);
        }
    };
    write_bands(pixels, stride, rows)
}

fn write_bands(pixels: &mut [u8], stride: usize, rows: impl Fn(&mut [u8], usize) + Sync) -> bool {
    if pixels.len() < SPLIT_MIN {
        rows(pixels, 0);
        return true;
    }
    // Each band is taken by one task only; the lock is never contended.
    let bands: Vec<Mutex<&mut [u8]>> = pixels
        .chunks_mut(stride * SPLIT_ROWS)
        .map(Mutex::new)
        .collect();
    snip_win::split(bands.len(), &|i| {
        if let Ok(mut band) = bands[i].lock() {
            rows(&mut band, i * SPLIT_ROWS);
        }
    })
}

/// Copies one premultiplied BGRA row into `dst` as straight-alpha BGRA in a single pass:
/// opaque runs copy directly, fully transparent runs zero directly, and only mixed blocks
/// unpremultiply pixel by pixel.
fn copy_row_straight(src: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support above.
            unsafe { copy_row_straight_avx2(src, dst) };
            return;
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: runtime-checked SSSE3 support above.
            unsafe { copy_row_straight_ssse3(src, dst) };
            return;
        }
    }
    copy_row_straight_scalar(src, dst);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_row_straight_avx2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_add_epi32, _mm256_and_si256, _mm256_blendv_epi8, _mm256_cmpeq_epi8,
        _mm256_cmpeq_epi32, _mm256_i32gather_epi32, _mm256_loadu_si256, _mm256_min_epi32,
        _mm256_movemask_epi8, _mm256_mullo_epi32, _mm256_or_si256, _mm256_set1_epi8,
        _mm256_set1_epi32, _mm256_setzero_si256, _mm256_slli_epi32, _mm256_srli_epi32,
        _mm256_storeu_si256, _mm256_sub_epi32,
    };

    const ALPHA_MASK: u32 = 0x8888_8888;
    let blocks = src.len().min(dst.len()) / 32;
    let all_ff = _mm256_set1_epi8(-1);
    let zero = _mm256_setzero_si256();
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    let recip_ptr = UNPREMUL_RECIP.as_ptr().cast::<i32>();

    for k in 0..blocks {
        let off = k * 32;
        // SAFETY: `k < blocks` ensures `off + 32 <= src.len().min(dst.len())`, and every
        // gathered alpha index `a` is in `0..=255` (`UNPREMUL_RECIP` has 256 `u32` entries).
        unsafe {
            let v = _mm256_loadu_si256(src_ptr.add(off).cast::<__m256i>());
            let opaque_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, all_ff)) as u32;
            if opaque_mask & ALPHA_MASK == ALPHA_MASK {
                _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), v);
            } else {
                let zero_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, zero)) as u32;
                if zero_mask & ALPHA_MASK == ALPHA_MASK {
                    _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), zero);
                } else {
                    let c255 = _mm256_set1_epi32(255);
                    let mask_ff = _mm256_set1_epi32(0xff);
                    let a = _mm256_srli_epi32(v, 24);
                    let half = _mm256_srli_epi32(a, 1);
                    let is_255 = _mm256_cmpeq_epi32(a, c255);
                    let recip = _mm256_i32gather_epi32::<4>(recip_ptr, a);

                    let b = _mm256_min_epi32(_mm256_and_si256(v, mask_ff), a);
                    let g = _mm256_min_epi32(_mm256_and_si256(_mm256_srli_epi32(v, 8), mask_ff), a);
                    let r =
                        _mm256_min_epi32(_mm256_and_si256(_mm256_srli_epi32(v, 16), mask_ff), a);

                    let unp = |c: __m256i| -> __m256i {
                        let num =
                            _mm256_add_epi32(_mm256_sub_epi32(_mm256_slli_epi32(c, 8), c), half);
                        let res = _mm256_srli_epi32(_mm256_mullo_epi32(num, recip), 24);
                        _mm256_blendv_epi8(res, c, is_255)
                    };
                    let ub = unp(b);
                    let ug = unp(g);
                    let ur = unp(r);
                    let out = _mm256_or_si256(
                        _mm256_or_si256(ub, _mm256_slli_epi32(ug, 8)),
                        _mm256_or_si256(_mm256_slli_epi32(ur, 16), _mm256_slli_epi32(a, 24)),
                    );
                    _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), out);
                }
            }
        }
    }
    copy_row_straight_exact(&src[blocks * 32..], &mut dst[blocks * 32..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn copy_row_straight_ssse3(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
        _mm_setzero_si128, _mm_storeu_si128,
    };

    const ALPHA_MASK: i32 = 0x8888;
    let blocks = src.len().min(dst.len()) / 16;
    let all_ff = _mm_set1_epi8(-1);
    let zero = _mm_setzero_si128();
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();

    for k in 0..blocks {
        let off = k * 16;
        // SAFETY: `k < blocks` ensures `off + 16 <= src.len().min(dst.len())`.
        unsafe {
            let v = _mm_loadu_si128(src_ptr.add(off).cast::<__m128i>());
            let opaque_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, all_ff));
            if opaque_mask & ALPHA_MASK == ALPHA_MASK {
                _mm_storeu_si128(dst_ptr.add(off).cast::<__m128i>(), v);
            } else {
                let zero_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, zero));
                if zero_mask & ALPHA_MASK == ALPHA_MASK {
                    _mm_storeu_si128(dst_ptr.add(off).cast::<__m128i>(), zero);
                } else {
                    copy_row_straight_exact(&src[off..off + 16], &mut dst[off..off + 16]);
                }
            }
        }
    }
    copy_row_straight_exact(&src[blocks * 16..], &mut dst[blocks * 16..]);
}

#[inline]
fn copy_row_straight_exact(src: &[u8], dst: &mut [u8]) {
    for (d, s) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0)
    {
        *d = unpremultiply(*s);
    }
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
            copy_row_straight_exact(s, d);
        }
    }
    copy_row_straight_exact(s_rem, d_rem);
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
            unsafe { copy_row_premultiplied_avx2(src, dst) };
            return;
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            // SAFETY: runtime-checked SSSE3 support above.
            unsafe { copy_row_premultiplied_ssse3(src, dst) };
            return;
        }
    }
    copy_row_premultiplied_scalar(src, dst);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_row_premultiplied_avx2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{
        __m256i, _mm256_add_epi16, _mm256_and_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256,
        _mm256_movemask_epi8, _mm256_mullo_epi16, _mm256_or_si256, _mm256_packus_epi16,
        _mm256_set1_epi8, _mm256_set1_epi16, _mm256_set1_epi32, _mm256_setzero_si256,
        _mm256_shufflehi_epi16, _mm256_shufflelo_epi16, _mm256_srli_epi16, _mm256_storeu_si256,
        _mm256_unpackhi_epi8, _mm256_unpacklo_epi8,
    };

    const ALPHA_MASK: u32 = 0x8888_8888;
    let blocks = src.len().min(dst.len()) / 32;
    let all_ff = _mm256_set1_epi8(-1);
    let zero = _mm256_setzero_si256();
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    for k in 0..blocks {
        let off = k * 32;
        // SAFETY: `k < blocks` ensures `off + 32 <= src.len().min(dst.len())`.
        unsafe {
            let v = _mm256_loadu_si256(src_ptr.add(off).cast::<__m256i>());
            let opaque_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, all_ff)) as u32;
            if opaque_mask & ALPHA_MASK == ALPHA_MASK {
                _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), v);
            } else {
                let zero_mask = _mm256_movemask_epi8(_mm256_cmpeq_epi8(v, zero)) as u32;
                if zero_mask & ALPHA_MASK == ALPHA_MASK {
                    _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), zero);
                } else {
                    let c128 = _mm256_set1_epi16(128);
                    let rgb_mask = _mm256_set1_epi32(0x00ff_ffff);
                    let a_mask = _mm256_set1_epi32(0xff00_0000u32 as i32);
                    let lo = _mm256_unpacklo_epi8(v, zero);
                    let hi = _mm256_unpackhi_epi8(v, zero);
                    let a_lo = _mm256_shufflehi_epi16::<0xFF>(_mm256_shufflelo_epi16::<0xFF>(lo));
                    let a_hi = _mm256_shufflehi_epi16::<0xFF>(_mm256_shufflelo_epi16::<0xFF>(hi));
                    let p_lo = _mm256_add_epi16(_mm256_mullo_epi16(lo, a_lo), c128);
                    let p_hi = _mm256_add_epi16(_mm256_mullo_epi16(hi, a_hi), c128);
                    let r_lo =
                        _mm256_srli_epi16(_mm256_add_epi16(p_lo, _mm256_srli_epi16(p_lo, 8)), 8);
                    let r_hi =
                        _mm256_srli_epi16(_mm256_add_epi16(p_hi, _mm256_srli_epi16(p_hi, 8)), 8);
                    let packed = _mm256_packus_epi16(r_lo, r_hi);
                    let out = _mm256_or_si256(
                        _mm256_and_si256(packed, rgb_mask),
                        _mm256_and_si256(v, a_mask),
                    );
                    _mm256_storeu_si256(dst_ptr.add(off).cast::<__m256i>(), out);
                }
            }
        }
    }
    copy_row_premultiplied_scalar(&src[blocks * 32..], &mut dst[blocks * 32..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "ssse3")]
unsafe fn copy_row_premultiplied_ssse3(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
        _mm_setzero_si128, _mm_storeu_si128,
    };

    const ALPHA_MASK: i32 = 0x8888;
    let blocks = src.len().min(dst.len()) / 16;
    let all_ff = _mm_set1_epi8(-1);
    let zero = _mm_setzero_si128();
    let src_ptr = src.as_ptr();
    let dst_ptr = dst.as_mut_ptr();
    for k in 0..blocks {
        let off = k * 16;
        // SAFETY: `k < blocks` ensures `off + 16 <= src.len().min(dst.len())`.
        unsafe {
            let v = _mm_loadu_si128(src_ptr.add(off).cast::<__m128i>());
            let opaque_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, all_ff));
            if opaque_mask & ALPHA_MASK == ALPHA_MASK {
                _mm_storeu_si128(dst_ptr.add(off).cast::<__m128i>(), v);
            } else {
                let zero_mask = _mm_movemask_epi8(_mm_cmpeq_epi8(v, zero));
                if zero_mask & ALPHA_MASK == ALPHA_MASK {
                    _mm_storeu_si128(dst_ptr.add(off).cast::<__m128i>(), zero);
                } else {
                    copy_row_premultiplied_scalar(&src[off..off + 16], &mut dst[off..off + 16]);
                }
            }
        }
    }
    copy_row_premultiplied_scalar(&src[blocks * 16..], &mut dst[blocks * 16..]);
}

#[inline]
fn copy_row_premultiplied_scalar(src: &[u8], dst: &mut [u8]) {
    for (to, &p) in dst
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(src.as_chunks::<4>().0)
    {
        *to = premultiply(p);
    }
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
    if read_u32(b, 12)? >> 16 == 24 {
        return decode_dib24(b);
    }
    if ![40, 52, 56, 108, 124].contains(&header) {
        return None;
    }
    let w = u32::try_from(read_u32(b, 4)? as i32).ok()?;
    let height = read_u32(b, 8)? as i32;
    let bits = read_u32(b, 12)? >> 16;
    let compression = read_u32(b, 16)?;
    let colours = read_u32(b, 32)? as usize;
    let h = height.unsigned_abs();
    if bits != 32 || !pastable(w, h) {
        return None;
    }
    let stride = (w as usize).checked_mul(4)?;
    let len = stride.checked_mul(h as usize)?;
    let mut offset = header.checked_add(colours.checked_mul(4)?)?;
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
        let bands: Vec<Mutex<&mut [u8]>> = bgra
            .chunks_mut(stride * SPLIT_ROWS)
            .map(Mutex::new)
            .collect();
        let whole = snip_win::split(bands.len(), &|i| {
            if let Ok(mut band) = bands[i].lock() {
                convert_band(&mut band, i * SPLIT_ROWS);
            }
        });
        drop(bands);
        if !whole {
            // A task panicked and may have left its band unwritten: do all of it here, as before
            // the work was split, so the result is whole or the panic surfaces as it did.
            convert_band(&mut bgra, 0);
        }
    }
    Some(Bitmap {
        size: Size { w, h },
        bgra,
    })
}

/// A packed 24-bit BI_RGB DIB (rows padded to four bytes) as an opaque bitmap.
fn decode_dib24(b: &[u8]) -> Option<Bitmap> {
    let header = read_u32(b, 0)? as usize;
    if ![40, 52, 56, 108, 124].contains(&header) || read_u32(b, 16)? != BI_RGB {
        return None;
    }
    let w = u32::try_from(read_u32(b, 4)? as i32).ok()?;
    let height = read_u32(b, 8)? as i32;
    let h = height.unsigned_abs();
    if !pastable(w, h) {
        return None;
    }
    let colours = read_u32(b, 32)? as usize;
    let offset = header.checked_add(colours.checked_mul(4)?)?;
    let row = (w as usize).checked_mul(3)?;
    let stride = row.checked_add(3)? & !3;
    let data = b.get(offset..)?.get(..stride.checked_mul(h as usize)?)?;
    let dst_stride = (w as usize) * 4;
    let mut bgra = vec![0u8; dst_stride * (h as usize)];
    let top_down = height < 0;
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
        let bands: Vec<Mutex<&mut [u8]>> = bgra
            .chunks_mut(dst_stride * SPLIT_ROWS)
            .map(Mutex::new)
            .collect();
        let whole = snip_win::split(bands.len(), &|i| {
            if let Ok(mut band) = bands[i].lock() {
                convert_band(&mut band, i * SPLIT_ROWS);
            }
        });
        drop(bands);
        if !whole {
            // A task panicked and may have left its band unwritten: do all of it here, as before
            // the work was split, so the result is whole or the panic surfaces as it did.
            convert_band(&mut bgra, 0);
        }
    }
    Some(Bitmap {
        size: Size { w, h },
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_request(order: u64, reply: Reply) -> Request {
        Request {
            content: Payload::Direct(Content::Text(format!("item {order}"))),
            ticket: ClipTicket { sequence: 7, order },
            answer: reply,
            asked: Instant::now(),
            started_owner: false,
        }
    }

    #[test]
    fn a_failed_wake_answers_now_and_cannot_place_the_copy_on_a_later_wake() {
        let limit = Duration::from_secs(5);
        let service = Arc::new(Mutex::new(Service::Idle));
        let other = Arc::clone(&service);
        let (send, answered) = mpsc::channel();
        let reply = Reply(Some(Box::new(move |result, _| {
            assert!(
                other.try_lock().is_ok(),
                "an answer can queue another request"
            );
            send.send(result).unwrap();
        })));
        assert!(enqueue(&service, text_request(1, reply)));
        let (again, wake) = mpsc::channel();
        let (sent, received) = mpsc::channel();
        let owner = Owner::start_with(limit, move |ready, inbox| {
            ready.send(Ok(7)).unwrap();
            wake.recv_timeout(limit).unwrap();
            let mut placed = 0;
            for r in inbox.try_iter() {
                r.serve(|_, _, _| {
                    placed += 1;
                    Ok(())
                });
            }
            sent.send(placed).unwrap();
        });
        let error = WinError::new("test: message queue full", E_FAIL.0);
        started(&service, owner, |_, msg| {
            assert_eq!(msg, WM_SNIP_REQUEST);
            Err(error)
        });
        let immediate = answered.try_recv();
        again.send(()).unwrap();
        assert_eq!(received.recv_timeout(limit).unwrap(), 0);
        assert_eq!(immediate, Ok(Err(error.into())));
        assert_eq!(answered.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn a_burst_needs_one_successful_wake_per_drain() {
        let limit = Duration::from_secs(5);
        let service = Mutex::new(Service::Idle);
        assert!(lock(&service).begin());
        let (resume, next) = mpsc::channel();
        let (done, drains) = mpsc::channel();
        let owner = Owner::start_with(limit, move |ready, inbox| {
            ready.send(Ok(7)).unwrap();
            for _ in 0..2 {
                next.recv_timeout(limit).unwrap();
                let mut orders = Vec::new();
                for r in inbox.try_iter() {
                    r.serve(|_, ticket, _| {
                        orders.push(ticket.order);
                        Ok(())
                    });
                }
                done.send(orders).unwrap();
            }
        });
        started(&service, owner, |_, _| panic!("nothing queued yet"));
        let posts = std::cell::Cell::new(0);
        let full = WinError::new("test: queue full", E_FAIL.0);
        let post = |hwnd, msg| {
            assert_eq!((hwnd, msg), (7, WM_SNIP_REQUEST));
            posts.set(posts.get() + 1);
            Ok(())
        };
        let (send, answers) = mpsc::channel();
        let submit = |i| {
            let tx = send.clone();
            text_request(
                i,
                Reply(Some(Box::new(move |result, _| {
                    tx.send((i, result)).unwrap();
                }))),
            )
        };
        for i in 1..=12 {
            assert!(!enqueue_with(&service, submit(i), post));
        }
        resume.send(()).unwrap();
        assert_eq!(
            drains.recv_timeout(limit).unwrap(),
            (1..=12).collect::<Vec<_>>()
        );
        for i in 1..=12 {
            assert_eq!(answers.try_recv(), Ok((i, Ok(()))));
        }
        assert!(!enqueue_with(&service, submit(13), |_, _| Err(full)));
        let failed = answers.try_recv();
        assert!(!enqueue_with(&service, submit(14), post));
        resume.send(()).unwrap();
        assert_eq!(drains.recv_timeout(limit).unwrap(), [14]);
        assert_eq!(failed, Ok((13, Err(full.into()))));
        assert_eq!(answers.try_recv(), Ok((14, Ok(()))));
        assert_eq!(posts.get(), 2);
    }

    #[test]
    fn a_copy_requested_by_an_answer_joins_the_running_drain() {
        let limit = Duration::from_secs(5);
        let service = Arc::new(Mutex::new(Service::Idle));
        let next = Arc::clone(&service);
        let (resume, wake) = mpsc::channel();
        let (report, orders) = mpsc::channel();
        let reply = Reply(Some(Box::new(move |result, _| {
            assert_eq!(result, Ok(()));
            let again = text_request(2, Reply(None));
            assert!(!enqueue_with(&next, again, |_, _| panic!("already awake")));
        })));
        assert!(enqueue(&service, text_request(1, reply)));
        let owner = Owner::start_with(limit, move |ready, inbox| {
            ready.send(Ok(7)).unwrap();
            wake.recv_timeout(limit).unwrap();
            let mut placed = Vec::new();
            for r in inbox.try_iter() {
                r.serve(|_, ticket, _| {
                    placed.push(ticket.order);
                    Ok(())
                });
            }
            report.send(placed).unwrap();
        });
        started(&service, owner, |_, _| Ok(()));
        resume.send(()).unwrap();
        assert_eq!(orders.recv_timeout(limit).unwrap(), [1, 2]);
    }

    fn exit_with_one_refused_close(starting: bool) {
        let limit = Duration::from_secs(5);
        let service = Mutex::new(Service::Idle);
        let (answer, replies) = mpsc::channel();
        let reply = Reply(Some(Box::new(move |result, _| {
            let _ = answer.send(result);
        })));
        assert!(enqueue(&service, text_request(1, reply)));

        let (send, posted) = mpsc::channel();
        let mut owner = Some(Owner::start_with(limit, move |ready, inbox| {
            ready.send(Ok(7)).unwrap();
            assert_eq!(posted.recv_timeout(limit).unwrap(), WM_SNIP_REQUEST);
            // Hold the queued copy until the close has been posted behind it.
            if posted.recv_timeout(limit) == Ok(WM_CLOSE) {
                for r in inbox.try_iter() {
                    r.serve(|_, _, _| Ok(()));
                }
            }
        }));
        let closes = Cell::new(0);
        let post = |hwnd, msg| {
            assert_eq!(hwnd, 7);
            if msg == WM_CLOSE {
                closes.set(closes.get() + 1);
                if closes.get() == 1 {
                    return Err(WinError::new("test: close not posted", E_FAIL.0));
                }
            }
            send.send(msg).unwrap();
            Ok(())
        };
        if !starting {
            started(&service, owner.take().unwrap(), post);
        }
        let flushed = flush_owner(|| {
            let closing = close_owner_with(&service, post);
            if let Some(owner) = owner.take() {
                started(&service, owner, post);
            }
            closing
        });
        assert_eq!(replies.try_recv(), Ok(Ok(())));
        assert_eq!(closes.get(), 2);
        assert!(flushed);
        assert!(matches!(*lock(&service), Service::Idle));
    }

    #[test]
    fn exit_retries_a_refused_close_and_finishes_the_queued_copy() {
        exit_with_one_refused_close(false);
    }

    #[test]
    fn exit_retries_a_refused_close_during_startup() {
        exit_with_one_refused_close(true);
    }

    #[test]
    fn a_panicking_owner_never_reports_a_successful_flush() {
        let limit = Duration::from_secs(5);
        let run = |starting: bool, bounded: bool| {
            let service = Mutex::new(Service::Idle);
            assert!(lock(&service).begin());
            let (send, posted) = mpsc::channel();
            let mut owner = Some(Owner::start_with(limit, move |ready, _| {
                ready.send(Ok(7)).unwrap();
                assert_eq!(posted.recv_timeout(limit).unwrap(), WM_CLOSE);
                panic!("owner failed while rendering the last copy");
            }));
            let post = |hwnd, msg| {
                assert_eq!((hwnd, msg), (7, WM_CLOSE));
                send.send(msg).unwrap();
                Ok(())
            };
            if !starting {
                started(&service, owner.take().unwrap(), post);
            }
            let mut close = || {
                let pending = close_owner_with(&service, post);
                if let Some(owner) = owner.take() {
                    started(&service, owner, post);
                }
                pending
            };
            if bounded {
                close().unwrap().within(limit)
            } else {
                flush_owner(close)
            }
        };
        assert_eq!(
            [
                run(false, false),
                run(true, false),
                run(false, true),
                run(true, true)
            ],
            [false; 4]
        );
    }

    #[test]
    fn bounded_flush_needs_a_finished_owner_and_honours_the_deadline() {
        let limit = Duration::from_secs(5);
        for starting in [false, true] {
            for release_now in [false, true] {
                let service = Mutex::new(Service::Idle);
                assert!(lock(&service).begin());
                let (release, gate) = mpsc::channel();
                let (send, posted) = mpsc::channel();
                let (exited, done) = mpsc::channel();
                let owner = Owner::start_with(limit, move |ready, _| {
                    ready.send(Ok(7)).unwrap();
                    assert_eq!(posted.recv_timeout(limit).unwrap(), WM_CLOSE);
                    gate.recv_timeout(limit).unwrap();
                    exited.send(()).unwrap();
                });
                let post = |hwnd, msg| {
                    assert_eq!((hwnd, msg), (7, WM_CLOSE));
                    send.send(msg).unwrap();
                    Ok(())
                };
                if release_now {
                    release.send(()).unwrap();
                }
                if starting {
                    let close = close_owner_with(&service, post).unwrap();
                    if release_now {
                        started(&service, owner, post);
                        assert!(close.within(limit));
                    } else {
                        assert!(!close.within(Duration::ZERO));
                        release.send(()).unwrap();
                        started(&service, owner, post);
                    }
                } else {
                    started(&service, owner, post);
                    let close = close_owner_with(&service, post).unwrap();
                    if release_now {
                        assert!(close.within(limit));
                    } else {
                        assert!(!close.within(Duration::ZERO));
                        release.send(()).unwrap();
                    }
                }
                done.recv_timeout(limit).unwrap();
                assert!(matches!(*lock(&service), Service::Idle));
            }
        }
    }

    #[test]
    fn a_failed_start_or_lost_reply_is_not_a_completed_flush() {
        for bounded in [false, true] {
            for startup_failed in [false, true] {
                let service = Mutex::new(Service::Idle);
                assert!(lock(&service).begin());
                let close = || {
                    let closing = close_owner(&service);
                    if startup_failed {
                        let error = WinError::new("test: startup failed", E_FAIL.0);
                        started(&service, Err(error), |_, _| panic!("no window"));
                    } else {
                        *lock(&service) = Service::Idle;
                    }
                    closing
                };
                if bounded {
                    assert!(!close().unwrap().within(Duration::ZERO));
                } else {
                    assert!(!flush_owner(close));
                }
            }
        }
    }

    #[test]
    fn exit_reports_a_second_refusal_without_trying_again() {
        let mut attempts = 0;
        assert!(!flush_owner(|| {
            attempts += 1;
            assert!(attempts <= 2);
            Some(Closing::Missed)
        }));
        assert_eq!(attempts, 2);
    }

    #[test]
    fn a_failed_close_keeps_the_owner_available_for_another_flush() {
        let limit = Duration::from_secs(5);
        for starting in [false, true] {
            let service = Mutex::new(Service::Idle);
            assert!(lock(&service).begin());
            let (end, close) = mpsc::channel();
            let running = Owner::start_with(limit, move |ready, _| {
                ready.send(Ok(7)).unwrap();
                let _ = close.recv_timeout(limit);
            });
            let reject = |hwnd, msg| {
                assert_eq!((hwnd, msg), (7, WM_CLOSE));
                Err(WinError::new("test: close not posted", E_FAIL.0))
            };
            let first = if starting {
                let pending = close_owner_with(&service, reject);
                started(&service, running, reject);
                pending
            } else {
                started(&service, running, |_, _| panic!("nothing queued"));
                close_owner_with(&service, reject)
            };
            assert!(
                matches!(*lock(&service), Service::Ready(_)),
                "starting={starting}"
            );
            assert!(!first.unwrap().within(limit));
            let Some(Closing::Ready(owner)) = close_owner_with(&service, |hwnd, msg| {
                assert_eq!((hwnd, msg), (7, WM_CLOSE));
                end.send(()).unwrap();
                Ok(())
            }) else {
                panic!("could not retry the flush");
            };
            owner.thread.join().unwrap();
            assert!(matches!(*lock(&service), Service::Idle));
        }
    }

    #[test]
    fn copies_and_flush_during_startup_reach_the_owner_in_order() {
        let service = Mutex::new(Service::Idle);
        let (answer, replies) = mpsc::channel();
        for i in 1..=3 {
            let tx = answer.clone();
            let reply = Reply(Some(Box::new(move |result, timing| {
                tx.send((i, result, timing.started_owner)).unwrap();
            })));
            assert_eq!(enqueue(&service, text_request(i, reply)), i == 1);
        }
        let Some(Closing::Starting(end)) = close_owner(&service) else {
            panic!("must flush queued copies before closing");
        };
        assert!(replies.try_recv().is_err());
        assert_eq!(end.try_recv(), Err(mpsc::TryRecvError::Empty));

        // A private channel stands in for window messages. No actual window,
        // clipboard or sequence number is needed.
        let (send, posted) = mpsc::channel();
        let limit = Duration::from_secs(5);
        let owner = Owner::start_with(limit, move |ready, inbox| {
            ready.send(Ok(7)).unwrap();
            assert_eq!(posted.recv_timeout(limit).unwrap(), WM_SNIP_REQUEST);
            for r in inbox.try_iter() {
                r.serve(|content, ticket, _| {
                    assert!(
                        matches!(content, Content::Text(t) if t == format!("item {}", ticket.order))
                    );
                    if ticket.order == 2 {
                        Err(ClipError::Busy)
                    } else {
                        Ok(())
                    }
                });
            }
            assert_eq!(posted.recv_timeout(limit).unwrap(), WM_CLOSE);
        });
        started(&service, owner, |hwnd, msg| {
            assert_eq!(hwnd, 7);
            send.send(msg).unwrap();
            Ok(())
        });
        assert_eq!(end.try_recv(), Ok(CloseResult::Finished));
        assert_eq!(end.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert_eq!(
            replies.try_iter().collect::<Vec<_>>(),
            [
                (1, Ok(()), true),
                (2, Err(ClipError::Busy), false),
                (3, Ok(()), false)
            ]
        );
        assert!(matches!(*lock(&service), Service::Idle));
    }

    #[test]
    fn failed_preload_answers_queued_copies_unlocked_and_allows_retry() {
        let service = Arc::new(Mutex::new(Service::Idle));
        assert!(lock(&service).begin());
        let other = service.clone();
        let (answer, reply) = mpsc::channel();
        let notify = Reply(Some(Box::new(move |result, _| {
            assert!(
                other.try_lock().is_ok(),
                "an answer may ask for another copy"
            );
            answer.send(result).unwrap();
        })));
        assert!(!enqueue(&service, text_request(1, notify)));
        let err = WinError::new("test: startup failed", E_FAIL.0);
        started(&service, Err(err), |_, _| panic!("no window"));
        assert_eq!(reply.try_recv(), Ok(Err(err.into())));
        assert_eq!(reply.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert!(lock(&service).begin());
    }

    #[test]
    fn a_late_owner_cannot_accept_a_copy_after_startup_times_out() {
        let (release, gate) = mpsc::channel::<()>();
        let (offered, accepted) = mpsc::channel();
        let (finished, result) = mpsc::channel();
        let caller = std::thread::spawn(move || {
            let started = Owner::start_with(Duration::ZERO, move |ready, _| {
                let _ = gate.recv();
                offered.send(ready.send(Ok(1)).is_ok()).unwrap();
            });
            finished.send(started.is_err()).unwrap();
        });
        // The channel holds creation until after the caller's deadline. This
        // outer bound just lets the test release both threads on a regression.
        let timed_out = result.recv_timeout(Duration::from_secs(2));
        drop(release);
        caller.join().unwrap();
        let took_it = accepted.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(timed_out, Ok(true), "startup blocked past its deadline");
        assert!(!took_it, "the owner outlived its caller");
    }

    /// A copy that comes late gives way to anything copied after it was asked for, and to
    /// nothing else: this program's older copies and a paste of their PNG do not hold it up.
    #[test]
    fn a_late_copy_never_replaces_a_newer_one() {
        let (older, newer) = (ClipTicket::at_sequence(5), ClipTicket::at_sequence(5));
        // A later request alone is no reason to abandon preparation.
        assert!(!older.superseded_by(0));
        assert!(older.superseded_by(newer.order));
        assert!(!newer.superseded_by(older.order));
        let at = |sequence, t: ClipTicket| ClipTicket { sequence, ..t };
        // Another program's, or nobody's: unchanged since, or changed.
        assert!(at(5, older).may_replace(false, || 5, 0));
        assert!(!at(5, older).may_replace(false, || 6, 0));
        // Windows does not tell: as before.
        assert!(at(0, older).may_replace(false, || 6, 0));
        assert!(at(5, older).may_replace(false, || 0, 0));
        // This program's own, whatever the count says.
        assert!(at(5, newer).may_replace(true, || 9, older.order));
        assert!(!at(9, older).may_replace(true, || 9, newer.order));
        // Another program copied after both.
        assert!(!at(5, newer).may_replace(false, || 9, older.order));

        // A system query cannot change any of these decisions.
        let unused = || panic!("a copy asked for an irrelevant clipboard count");
        assert!(at(5, newer).may_replace(true, unused, older.order));
        assert!(at(0, newer).may_replace(false, unused, 0));
        assert!(!at(5, older).may_replace(false, unused, newer.order));
    }

    #[test]
    fn a_newer_copy_still_counts_after_the_owner_changes_and_the_sequence_is_unavailable() {
        let earlier = ClipTicket::at_sequence(5);
        let later = ClipTicket::at_sequence(5);
        for (asked, now) in [(0, 7), (5, 0), (0, 0)] {
            let stale = ClipTicket {
                sequence: asked,
                ..earlier
            };
            let fresh = ClipTicket {
                sequence: asked,
                ..later
            };
            // Windows cannot tell, but the newer local placement is conclusive.
            assert!(!stale.may_replace(false, || now, later.order));
            // Keep the fallback for a genuinely newer request.
            assert!(fresh.may_replace(false, || now, earlier.order));
        }
    }

    #[test]
    fn a_timed_out_pin_releases_its_pixels_while_the_owner_is_blocked() {
        let image = Bitmap::new(Size { w: 17, h: 31 });
        let png = Arc::new(encode_png_fast(&image, || false).unwrap());
        let bytes = Arc::downgrade(&png);
        let content = pin_image(png).unwrap();
        let Content::Image(Dib::Of(ref picture), _) = content else {
            panic!("expected a picture")
        };
        let pixels = Arc::downgrade(picture);

        let (answer, answered) = counting();
        let waiting = Arc::new(Mutex::new(Some(content)));
        let request = Request {
            content: Payload::Waiting(Arc::clone(&waiting)),
            ticket: ClipTicket::at_sequence(7),
            answer,
            asked: Instant::now(),
            started_owner: false,
        };
        assert!(matches!(
            wait_for_answer(&answered, &waiting, Duration::ZERO),
            Err(ClipError::Win(_))
        ));
        assert_eq!((pixels.strong_count(), bytes.strong_count()), (0, 0));
        request.serve(|_, _, _| panic!("placed after timeout"));
        assert!(matches!(answered.try_recv(), Ok(Err(ClipError::Win(_)))));
        assert!(answered.try_recv().is_err());
    }

    #[test]
    fn a_copy_timeout_does_not_wait_on_a_suspended_owner() {
        let waiting = Mutex::new(Some(Content::Text("held".to_owned())));
        let mut owner = lock(&waiting);
        let mut waits = 0;
        let result = wait_for_reply(&waiting, || {
            waits += 1;
            None
        });
        assert_eq!(result, Err(ClipError::Unknown));
        assert_eq!(waits, 2);
        assert!(matches!(owner.take(), Some(Content::Text(text)) if text == "held"));
    }

    /// A copy given up is never placed later, when the file made for it may be gone; one
    /// being placed as the wait ends still says how it went. Nothing here is a clipboard.
    #[test]
    fn a_copy_given_up_is_never_placed_later() {
        let (answer, answered) = mpsc::channel();
        let waiting = Arc::new(Mutex::new(Some(Content::Files(Vec::new()))));
        let request = |waiting: &Arc<_>, answer: Sender<_>| Request {
            content: Payload::Waiting(Arc::clone(waiting)),
            ticket: ClipTicket::at_sequence(7),
            answer: Reply(Some(Box::new(move |result, _| {
                let _ = answer.send(result);
            }))),
            asked: Instant::now(),
            started_owner: false,
        };
        let late = request(&waiting, answer);
        assert!(wait_for_answer(&answered, &waiting, Duration::ZERO).is_err());
        late.serve(|_, _, _| panic!("placed after it was given up"));

        let (answer, answered) = mpsc::channel();
        let waiting = Arc::new(Mutex::new(Some(Content::Files(Vec::new()))));
        let slow = request(&waiting, answer);
        let (placing, begun) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let owner = std::thread::spawn(move || {
            slow.serve(|_, _, _| {
                placing.send(()).unwrap();
                gate.recv().unwrap();
                Ok(())
            });
        });
        begun.recv().unwrap();
        // Keep placement in progress until the caller grants the second wait.
        let mut waits = 0;
        let waited = wait_for_reply(&waiting, || {
            waits += 1;
            if waits == 1 {
                return answered.recv_timeout(Duration::ZERO).ok();
            }
            release.send(()).unwrap();
            answered.recv_timeout(Duration::from_secs(5)).ok()
        });
        assert_eq!(waits, 2);
        assert_eq!(waited, Ok(()));
        assert!(owner.join().is_ok());

        let (answer, answered) = mpsc::channel();
        let waiting = Arc::new(Mutex::new(Some(Content::Files(Vec::new()))));
        let stuck = request(&waiting, answer);
        let (placing, begun) = mpsc::channel();
        let (release, gate) = mpsc::channel::<()>();
        let owner = std::thread::spawn(move || {
            stuck.serve(|_, _, _| {
                let _ = placing.send(());
                let _ = gate.recv();
                Ok(())
            });
        });
        assert!(begun.recv().is_ok());
        let waited = wait_for_answer(&answered, &waiting, Duration::from_millis(5));
        assert_eq!(waited, Err(ClipError::Unknown), "it may still come");
        drop(release);
        assert!(owner.join().is_ok());
    }

    /// A BITMAPINFOHEADER of `w` by `height` (negative: top-down) at `bits` per pixel,
    /// BI_RGB, then `pixels`.
    fn dib(w: i32, height: i32, bits: u32, pixels: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for field in [
            40u32,
            w as u32,
            height as u32,
            1 | (bits << 16),
            BI_RGB,
            0,
            0,
            0,
            0,
            0,
        ] {
            out.extend_from_slice(&field.to_le_bytes());
        }
        out.extend_from_slice(pixels);
        out
    }

    #[test]
    fn a_pasted_picture_is_read_from_a_dib_of_24_or_32_bits() {
        // 2 x 2, bottom-up: the last row in the block is the top one. 24-bit rows are
        // padded to 8 bytes.
        let rows24 = [[10, 20, 30, 40, 50, 60, 0, 0], [1, 2, 3, 4, 5, 6, 0, 0]].concat();
        let b = picture_of(|| None, || None, || Some(dib(2, 2, 24, &rows24))).unwrap();
        assert_eq!(b.size, Size { w: 2, h: 2 });
        assert_eq!(
            b.bgra,
            [1, 2, 3, 255, 4, 5, 6, 255, 10, 20, 30, 255, 40, 50, 60, 255]
        );
        // 32-bit, top-down, alpha bytes all 0: opaque.
        let rows32 = [1, 2, 3, 0, 4, 5, 6, 0];
        let b = picture_of(|| None, || None, || Some(dib(2, -1, 32, &rows32))).unwrap();
        assert_eq!(b.bgra, [1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn dib_rows_match_scalar_premultiplication_in_both_directions() {
        for w in [1, 3, 512, 513] {
            let mut rows = vec![0; w * 4 * 3];
            for (i, p) in rows.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *p = [i as u8, (i >> 2) as u8, 177, 255];
            }
            for mixed in [false, true] {
                if mixed {
                    // A whole zero-alpha row is transparent when another row uses alpha.
                    for p in rows[..w * 4].as_chunks_mut::<4>().0 {
                        p[3] = 0;
                    }
                    rows[w * 8 - 1] = 128;
                }
                for height in [-3, 3] {
                    let mut expected = Vec::new();
                    for y in 0..3 {
                        let start = if height < 0 { y } else { 2 - y } * w * 4;
                        for &p in rows[start..start + w * 4].as_chunks::<4>().0 {
                            expected.extend_from_slice(&premultiply(p));
                        }
                    }
                    let bytes = dib(w as i32, height, 32, &rows);
                    assert_eq!(decode_dib(&bytes).unwrap().bgra, expected);
                }
            }
        }
    }

    #[test]
    fn a_pasted_picture_prefers_the_png_and_skips_what_is_no_picture() {
        let mut png_pic = Bitmap::new(Size { w: 3, h: 1 });
        png_pic.bgra.fill(255);
        let png = crate::encode::encode_png(&png_pic);
        let dib32 = dib(1, 1, 32, &[9, 9, 9, 255]);
        let from_png = picture_of(|| Some(png.clone()), || None, || Some(dib32.clone()));
        assert_eq!(from_png.unwrap().size, Size { w: 3, h: 1 });
        // Text or garbage in a picture's place: the next form, else nothing.
        let from_dib = picture_of(|| Some(b"not a png".to_vec()), || None, || Some(dib32));
        assert_eq!(from_dib.unwrap().size, Size { w: 1, h: 1 });
        assert!(picture_of(|| None, || Some(vec![0; 12]), || None).is_none());
        assert!(picture_of::<&[u8]>(|| None, || None, || None).is_none());
    }

    fn counting() -> (Reply, Receiver<Result<(), ClipError>>) {
        let (tx, rx) = mpsc::channel();
        let reply = Reply(Some(Box::new(move |r, _| {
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

    /// A tall picture (64 x 30,000, taller than one bitmap of the graphics card holds and
    /// well above `SPLIT_MIN`) copies and comes back whole: as the CF_DIBV5 and the PNG a
    /// copy places, and the PNG a save writes. In memory: the clipboard is never opened.
    #[test]
    fn a_tall_picture_copies_and_saves_and_reads_back_whole() {
        let size = Size { w: 64, h: 30_000 };
        let mut tall = Bitmap::new(size);
        for (i, px) in tall.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % 64, i / 64);
            *px = [(x * 7 + y) as u8, (y * 13) as u8, (y >> 8) as u8, 255];
        }
        assert_eq!(decode_dib(&dibv5(&tall)).as_ref(), Some(&tall), "CF_DIBV5");
        let png = encode_png_fast(&tall, || false).unwrap();
        assert_eq!(decode_png(&png).as_ref(), Some(&tall), "the copy's PNG");
        let saved = crate::save::encode_for_file(&tall, snip_settings::ImageFormat::Png);
        assert_eq!(decode_png(&saved).as_ref(), Some(&tall), "the saved PNG");
    }

    /// A screenshot-like picture: flat panels, rows of glyph-like strokes and a noisy
    /// photo area, opaque.
    #[cfg(feature = "manual-benches")]
    fn busy(w: u32, h: u32) -> Bitmap {
        let mut b = Bitmap::new(Size { w, h });
        let mut seed = 0x2545_f491_u32;
        for y in 0..h {
            for x in 0..w {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let panel = ((x / 640) * 37 + (y / 360) * 91) as u8;
                let px = if (x % 1280) > 900 && (y % 1080) > 700 {
                    // A photo: noise round a gradient.
                    let n = (seed & 31) as u8;
                    [
                        (x as u8).wrapping_add(n),
                        (y as u8).wrapping_add(n),
                        n.wrapping_mul(3),
                        255,
                    ]
                } else if (y % 24) < 14 && (x % 9) < 2 && ((x / 9 + y / 24) % 7) != 0 {
                    // Text: dark strokes on the panel.
                    [20, 20, 24, 255]
                } else {
                    [panel, panel.wrapping_add(40), panel.wrapping_add(80), 255]
                };
                let at = ((y * w + x) * 4) as usize;
                b.bgra[at..at + 4].copy_from_slice(&px);
            }
        }
        b
    }

    /// Timings and sizes of a copy's formats (CF_DIBV5, the delayed PNG) and a save's
    /// encodes (PNG, JPEG) at 4K and 3840 x 30,000: run by hand, provisional.
    #[cfg(feature = "manual-benches")]
    #[test]
    #[ignore = "measure: run by hand"]
    fn measure_copy_and_save_encodes() {
        let mut cut = busy(3840, 2160);
        cut.bgra[..4].fill(0);
        for (label, b) in [
            ("4k", busy(3840, 2160)),
            ("4k_rgba", cut),
            ("tall", busy(3840, 30_000)),
        ] {
            for round in 0..3 {
                let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
                let t = std::time::Instant::now();
                let dib = dibv5(&b);
                let dib_ms = ms(t);
                drop(dib);
                let t = std::time::Instant::now();
                let png = encode_png_fast(&b, || false).unwrap();
                let copy_png_ms = ms(t);
                let t = std::time::Instant::now();
                let saved = crate::save::encode_for_file(&b, snip_settings::ImageFormat::Png);
                let save_png_ms = ms(t);
                let t = std::time::Instant::now();
                let jpg = crate::save::encode_for_file(&b, snip_settings::ImageFormat::Jpg);
                let save_jpg_ms = ms(t);
                eprintln!(
                    "MEASURE encode {label} round={round} dib_ms={dib_ms:.1} copy_png_ms={copy_png_ms:.1} \
                     save_png_ms={save_png_ms:.1} save_jpg_ms={save_jpg_ms:.1} copy_png_mb={:.2} \
                     save_png_mb={:.2} save_jpg_mb={:.2}",
                    png.len() as f64 / 1e6,
                    saved.len() as f64 / 1e6,
                    jpg.len() as f64 / 1e6
                );
            }
        }
    }

    fn edited_rows(w: u32, h: u32, opaque: bool) -> Arc<EditedPicture> {
        use snip_geometry::Rect;
        let mut base = crate::encode::tests::pattern(w + 9, h + 13);
        let crop = Rect {
            left: 3,
            top: 5,
            right: 3 + w as i32,
            bottom: 5 + h as i32,
        };
        let mut bands = Vec::new();
        for top in [crop.top, crop.top + 61, crop.bottom - 5] {
            let area = Rect {
                top,
                bottom: top + 5,
                ..crop
            };
            let mut rows = crate::encode::tests::pattern(w, 5);
            if opaque {
                for pixel in rows.bgra.as_chunks_mut::<4>().0 {
                    pixel[3] = 255;
                }
            }
            bands.push((area, rows));
        }
        if opaque {
            for pixel in base.bgra.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
        Arc::new(EditedPicture::new(Arc::new(base), crop, bands).unwrap())
    }

    #[test]
    fn a_cropped_dib_and_its_delayed_png_match_the_finished_picture() {
        for (w, h) in [(31, 77), (643, 417), (67, 16_415)] {
            for opaque in [false, true] {
                let rows = edited_rows(w, h, opaque);
                let full = rows.bitmap().unwrap();
                let expected = dibv5_reference(&full);
                for worker in [None, png_worker()] {
                    let (mut block, source) = Dib::Rows(Arc::clone(&rows)).prepare().unwrap();
                    assert_eq!(block.bytes(), expected.as_slice());
                    let shared = ClipPng::default();
                    let pending = PendingPng::encode(source, shared.clone(), worker);
                    let png = pending.bytes();
                    assert_eq!(Arc::strong_count(&rows), 1);
                    assert!(Arc::ptr_eq(&shared.get().unwrap(), &png));
                    let expected = if worker.is_some() {
                        encode_png_fast_atomic(&full, &AtomicBool::new(false))
                    } else {
                        encode_png_fast(&full, || false)
                    };
                    assert_eq!(png.as_slice(), expected.unwrap().as_slice());
                }
            }
        }
    }

    #[test]
    fn cancelling_queued_rows_releases_the_crop_before_the_worker_starts() {
        let rows = edited_rows(673, 401, false);
        assert!(
            rows.encode_png_fast_atomic(&AtomicBool::new(true))
                .is_none()
        );
        let held = Arc::downgrade(&rows);
        let (worker, queue) = mpsc::channel();
        let (_, source) = Dib::Rows(rows).prepare().unwrap();
        let shared = ClipPng::default();
        let pending = PendingPng::encode(source, shared.clone(), Some(&worker));
        assert_eq!(held.strong_count(), 1);
        drop(pending);
        assert_eq!(held.strong_count(), 0);
        let job = queue.try_recv().unwrap();
        assert!(job.stop.load(Ordering::Acquire));
        assert!(job.source.recv_timeout(Duration::ZERO).is_none());
        assert!(shared.get().is_none());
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
            // A transparent row that kept its colours (invalid input, zeroed), and a row
            // whose pairs of pixels mix opaque, transparent and partly transparent ones.
            set(x, 3, [9, 8, 7, 0]);
            set(
                x,
                5,
                [
                    [1, 2, 3, 255],
                    [4, 5, 6, 0],
                    [0, 0, 0, 0],
                    [7, 60, 9, 77],
                    [5, 5, 5, 255],
                ][x as usize % 5],
            );
        }
        for b in [&opaque, &partly] {
            assert_eq!(dibv5(b), dibv5_reference(b));
        }
        // Over `SPLIT_MIN`: written in bands by several threads, the same bytes.
        let mut large = crate::encode::tests::pattern(700, 400);
        large.bgra[4 * 700 * 399..4 * 700 * 399 + 4].copy_from_slice(&[10, 20, 30, 128]);
        assert!(large.bgra.len() >= SPLIT_MIN);
        assert!(dibv5(&large) == dibv5_reference(&large));
    }

    #[test]
    fn pin_copy_reuses_its_png_and_releases_the_dib_source_without_encoding() {
        assert!(pin_image(Arc::new(vec![0; 8])).is_err());
        let mut encodes = [0; 2];
        for width in [13, 27, 51] {
            // Transparent, partly transparent and opaque pixels in the same row.
            let picture = crate::encode::tests::pattern(width, 7);
            let png = Arc::new(crate::encode_png(&picture));
            for (i, count) in encodes.iter_mut().enumerate() {
                let Content::Image(Dib::Of(bitmap), shared) = pin_image(Arc::clone(&png)).unwrap()
                else {
                    unreachable!()
                };
                assert_eq!(dibv5(&bitmap), dibv5_reference(&picture));
                let source = Arc::downgrade(&bitmap);
                // Before reuse the same decode was passed to copy_image.
                let shared = if i == 0 { ClipPng::default() } else { shared };
                let pending = PendingPng::start(PngSource::Ready(bitmap), shared);
                // Include the synchronous fallback when the PNG worker cannot start.
                if matches!(
                    pending.job,
                    Some(PngJob::Encoding(_) | PngJob::NotStarted(..))
                ) {
                    *count += 1;
                }
                if i == 1 {
                    assert_eq!(source.strong_count(), 0);
                }
                let rendered = pending.bytes();
                assert_eq!(Arc::ptr_eq(&rendered, &png), i == 1);
                assert_eq!(decode_png(&rendered).as_ref(), Some(&picture));
            }
        }
        assert_eq!(encodes, [3, 0]);
    }

    #[test]
    fn the_kept_picture_is_let_go_once_the_png_is_made() {
        let b = Arc::new(crate::encode::tests::pattern(64, 48));
        let expected = decode_png(&crate::encode::encode_png(&b));
        let picture = Arc::downgrade(&b);
        let shared = ClipPng::default();
        let pending = PendingPng::start(PngSource::Ready(b), shared.clone());
        // Nobody asked for the PNG yet; the picture goes as soon as the encoder is done.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while picture.strong_count() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(picture.strong_count(), 0, "the full picture is still kept");
        let png = pending.bytes();
        assert_eq!(decode_png(&png), expected);
        // The copy's owner gets the very same bytes, not a second encode.
        assert!(shared.get().is_some_and(|s| Arc::ptr_eq(&s, &png)));
    }

    #[test]
    fn cancelled_pngs_release_their_pixels_before_the_worker_is_free() {
        let (sender, receiver) = picture_channel();
        // Keep the worker at the first job without relying on the encoder's speed.
        let blocked = lock(&sender.0.0);
        let first = PendingPng::start(PngSource::Later(receiver), ClipPng::default());
        let mut old = Vec::new();
        for _ in 0..12 {
            let picture = Arc::new(crate::encode::tests::pattern(400, 300));
            old.push(Arc::downgrade(&picture));
            drop(PendingPng::start(
                PngSource::Ready(picture),
                ClipPng::default(),
            ));
        }
        let latest = Arc::new(crate::encode::tests::pattern(97, 81));
        let pending = PendingPng::start(PngSource::Ready(Arc::clone(&latest)), ClipPng::default());
        let held = old.iter().filter(|w| w.strong_count() != 0).count();
        drop(blocked);
        drop(first);
        assert_eq!(decode_png(&pending.bytes()).as_ref(), Some(&*latest));
        assert_eq!(held, 0, "superseded pictures held in the queue");
    }

    #[test]
    fn a_missing_or_disconnected_png_worker_keeps_only_the_wanted_copy() {
        let (worker, inbox) = mpsc::channel();
        drop(inbox);
        for worker in [None, Some(&worker)] {
            for delayed in [false, true] {
                for render in [false, true] {
                    let original = crate::encode::tests::pattern(17, 29);
                    let bitmap = Arc::new(original.clone());
                    let pixels = Arc::downgrade(&bitmap);
                    let source = if delayed {
                        let (tx, rx) = picture_channel();
                        tx.send(bitmap);
                        PngSource::Later(rx)
                    } else {
                        PngSource::Ready(bitmap)
                    };
                    let shared = ClipPng::default();
                    let pending = PendingPng::encode(source, shared.clone(), worker);
                    assert_eq!(pixels.strong_count(), 1);
                    if render {
                        let png = pending.bytes();
                        assert_eq!(decode_png(&png).as_ref(), Some(&original));
                        assert!(Arc::ptr_eq(&shared.get().unwrap(), &png));
                    } else {
                        drop(pending);
                        assert!(shared.get().is_none());
                    }
                    assert_eq!(pixels.strong_count(), 0);
                }
            }
        }
    }

    #[test]
    fn a_replaced_png_tells_its_encoder_to_stop() {
        let b = Arc::new(crate::encode::tests::pattern(16, 16));
        let older = PendingPng::start(PngSource::Ready(Arc::clone(&b)), ClipPng::default());
        let stop = Arc::clone(&older.stop);
        // As `place` does for a newer copy (and WM_DESTROYCLIPBOARD for an emptied clipboard).
        let slot = Cell::new(Some(older));
        let pin = Arc::new(crate::encode_png(&b));
        let held = Arc::downgrade(&pin);
        slot.set(Some(PendingPng::start(
            PngSource::Ready(Arc::clone(&b)),
            ClipPng::made(pin),
        )));
        assert!(stop.load(Ordering::Relaxed), "the older encode goes on");
        assert_eq!(held.strong_count(), 1);
        slot.set(Some(PendingPng::start(
            PngSource::Ready(Arc::clone(&b)),
            ClipPng::default(),
        )));
        assert_eq!(held.strong_count(), 0, "superseded pin still held");
        let newer = slot.take().unwrap();
        assert!(!newer.stop.load(Ordering::Relaxed));
        assert_eq!(decode_png(&newer.bytes()).as_ref(), Some(&*b));
    }

    #[test]
    fn new_global_blocks_have_initialized_bytes_before_any_slice_is_exposed() {
        use windows::Win32::System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT};

        // Do not read any memory unless the requested flags guarantee initialization.
        for len in [0, 1, 257, 2048, 4097, 3840 * 2160 * 4 + V5_HEADER] {
            let (flags, capacity) = global_layout(len).unwrap();
            assert!(flags.contains(GMEM_MOVEABLE | GMEM_ZEROINIT));
            assert_eq!(capacity, len.max(1));
        }
        assert!(global_layout(isize::MAX as usize + 1).is_err());
        for len in [0, 1, 257, 2048, 4097] {
            let _memory = global_with(len, |bytes| {
                assert_eq!(bytes.len(), len);
                assert!(bytes.iter().all(|b| *b == 0));
            })
            .unwrap();
        }
        let mut block = DibBlock::new(Size { w: 17, h: 11 }).unwrap();
        let pixels = block.pixels_mut();
        assert_eq!(pixels.len(), 17 * 11 * 4);
        assert!(pixels.iter().all(|b| *b == 0));
        pixels[0] = 37;
        let memory = block.into_global();
        // SAFETY: this test owns the block. It never gives it to Windows.
        let data = unsafe { GlobalLock(memory.raw()) }.cast::<u8>();
        assert!(!data.is_null());
        // SAFETY: the header and the full pixel array are initialized and locked.
        assert_eq!(unsafe { *data.add(V5_HEADER) }, 37);
        // SAFETY: matches the test's lock above.
        let _ = unsafe { GlobalUnlock(memory.raw()) };
    }

    /// A block whose rows were written straight (bottom-up, as a read back writes them) is
    /// the CF_DIBV5 a copy of the picture makes; its PNG waits for the picture to come.
    #[test]
    fn a_block_written_from_rows_matches_the_picture_and_its_png_waits_for_it() {
        let b = crate::encode::tests::pattern(23, 7);
        let mut opaque = b.clone();
        for px in opaque.bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let mut block = DibBlock::new(opaque.size).unwrap();
        let stride = opaque.size.w as usize * 4;
        for (dst, src) in block
            .pixels_mut()
            .chunks_exact_mut(stride)
            .zip(opaque.bgra.chunks_exact(stride).rev())
        {
            dst.copy_from_slice(src);
        }
        assert_eq!(block.bytes(), dibv5(&opaque).as_slice());
        assert_eq!(
            DibBlock::of(&opaque).unwrap().bytes(),
            dibv5(&opaque).as_slice()
        );

        let (tx, rx) = picture_channel();
        let shared = ClipPng::default();
        let pending = PendingPng::start(PngSource::Later(rx), shared.clone());
        tx.send(Arc::new(opaque.clone()));
        assert_eq!(decode_png(&pending.bytes()).as_ref(), Some(&opaque));
        assert!(shared.get().is_some());
        // The picture never comes: no PNG, and nothing waits for ever.
        let (tx, rx) = picture_channel();
        let pending = PendingPng::start(PngSource::Later(rx), ClipPng::default());
        drop(tx);
        assert!(pending.bytes().is_empty());
        // Its sender is kept but never sends (the UI thread is stuck at the session's end):
        // the wait gives up instead of holding the clipboard open for ever.
        let (tx, rx) = picture_channel();
        let pending = PendingPng::start(PngSource::Later(rx), ClipPng::default());
        assert!(pending.bytes().is_empty());
        drop(tx);
    }

    #[test]
    fn a_picture_arriving_after_the_png_deadline_is_released_without_a_paste() {
        fn try_now(rx: PictureReceiver) -> Option<Arc<Bitmap>> {
            match rx.recv_timeout(Duration::ZERO)? {
                PngInput::Bitmap(b) => Some(b),
                PngInput::Rows(_) => panic!("a plain sender returned edited rows"),
            }
        }

        let (tx, rx) = picture_channel();
        // Just like PendingPng, keep the cancellation handle until the
        // next paste or copy, even after the worker has given up.
        let cancel = Arc::clone(&rx.0);
        assert!(try_now(rx).is_none());
        let picture = Arc::new(crate::encode::tests::pattern(41, 13));
        let held = Arc::downgrade(&picture);
        tx.send(picture);
        assert_eq!(held.strong_count(), 0);
        drop(cancel);

        // A picture delivered before the last check still goes through.
        let (tx, rx) = picture_channel();
        let picture = Arc::new(crate::encode::tests::pattern(17, 29));
        tx.send(Arc::clone(&picture));
        assert!(Arc::ptr_eq(&try_now(rx).unwrap(), &picture));
    }

    #[test]
    fn cancelled_later_picture_wakes_waiter_without_waiting_for_timeout() {
        let (_tx, rx) = picture_channel();
        let cancel = Arc::clone(&rx.0);
        let started = Instant::now();
        let waiter = std::thread::spawn(move || rx.recv_timeout(Duration::from_secs(10)));
        {
            let mut s = lock(&cancel.0);
            s.cancelled = true;
            cancel.1.notify_all();
        }
        assert!(waiter.join().unwrap().is_none());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "cancellation must wake the waiter immediately rather than waiting out the timeout"
        );

        // Dropping a superseded `Later` PendingPng unblocks `png_worker` for the next copy.
        let (_stuck_tx, stuck_rx) = picture_channel();
        let older = PendingPng::start(PngSource::Later(stuck_rx), ClipPng::default());
        let b = Arc::new(crate::encode::tests::pattern(16, 16));
        let newer = PendingPng::start(PngSource::Ready(Arc::clone(&b)), ClipPng::default());
        drop(older);
        assert!(!newer.bytes().is_empty());
    }

    #[test]
    fn file_paste_needs_a_complete_list_beyond_the_header() {
        let paths = [PathBuf::from(r"C:\α\📷.png"), PathBuf::from(r"D:\two.jpg")];
        for count in [1, 2] {
            let names = &paths[..count];
            let mut list = drop_files_block(names);
            assert_eq!(parse_drop_files(&list).as_deref(), Some(names));
            // Ending after the first name of a pair must not turn it into a single file.
            for end in 0..list.len() {
                assert!(parse_drop_files(&list[..end]).is_none(), "cut at {end}");
            }
            // Offsets are in bytes and GlobalSize can include trailing padding.
            list.splice(20..20, [1; 8]);
            list[..4].copy_from_slice(&28u32.to_le_bytes());
            list.extend_from_slice(&[42, 0, 7]);
            assert_eq!(parse_drop_files(&list).as_deref(), Some(names));
            // The point and flags in the header cannot be part of a name.
            list[4..8].copy_from_slice(&42u32.to_le_bytes());
            list[..4].copy_from_slice(&4u32.to_le_bytes());
            assert!(parse_drop_files(&list).is_none());
        }
    }

    #[test]
    fn paste_refuses_a_new_copy_before_reading_any_format() {
        let image = || Ok((Bitmap::new(Size { w: 1, h: 1 }), "png"));
        let file = || Ok(Some(vec![PathBuf::from("new.png")]));
        let empty = || Err(PasteFailure::Empty);
        assert_eq!(
            requested_paste(1, 2, image, file).err(),
            Some(PasteFailure::Changed)
        );
        assert_eq!(
            requested_paste(1, 2, empty, file).err(),
            Some(PasteFailure::Changed)
        );
        assert!(matches!(
            requested_paste(1, 1, empty, file),
            Ok(Pasted::File(_))
        ));
        assert_eq!(
            requested_paste(0, 0, image, file).err(),
            Some(PasteFailure::Read)
        );
    }

    #[test]
    fn paste_failures_distinguish_empty_read_and_invalid() {
        assert!(matches!(
            open_failure(windows::Win32::Foundation::E_ACCESSDENIED),
            ClipError::Busy
        ));
        assert!(
            matches!(open_failure(E_INVALIDARG), ClipError::Win(e) if e.code == E_INVALIDARG.0)
        );
        for why in [PasteFailure::Busy, PasteFailure::Read] {
            assert_eq!(
                requested_paste(1, 1, || Err(why), || Ok(None)).err(),
                Some(why)
            );
        }
        let absent = || Ok(None::<Vec<u8>>);
        assert_eq!(
            read_picture(absent, absent, absent).err(),
            Some(PasteFailure::Empty)
        );
        assert_eq!(
            read_picture(|| Err(PasteFailure::Read), absent, absent).err(),
            Some(PasteFailure::Read)
        );
        assert_eq!(
            read_picture(absent, absent, || Ok(Some(vec![0]))).err(),
            Some(PasteFailure::Invalid)
        );
    }

    /// A valid 8-bit grey PNG of `w` by `h` black pixels, a few hundred kilobytes long
    /// however large it claims to be: its pixel data, all zeros, as one fixed-Huffman
    /// deflate block of a literal 0 and back-references of 258 bytes.
    fn zero_png(w: u32, h: u32) -> Vec<u8> {
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
            out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes());
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(body);
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out.extend_from_slice(&crc.sum().to_be_bytes());
        }
        struct Bits(Vec<u8>, u32, u8);
        impl Bits {
            /// `n` bits of `v`, least significant first.
            fn put(&mut self, v: u32, n: u8) {
                for i in 0..n {
                    if self.2 == 0 {
                        self.0.push(0);
                    }
                    let last = self.0.len() - 1;
                    self.0[last] |= u8::from((v >> i) & 1 == 1) << self.2;
                    self.2 = (self.2 + 1) % 8;
                }
                self.1 += u32::from(n);
            }
            /// A Huffman code of `n` bits, most significant first.
            fn code(&mut self, v: u32, n: u8) {
                for i in (0..n).rev() {
                    self.put((v >> i) & 1, 1);
                }
            }
        }
        let total = u64::from(h) * (u64::from(w) + 1);
        let mut z = Bits(vec![0x78, 0x01], 0, 0);
        z.put(1, 1); // the final block
        z.put(1, 2); // fixed Huffman codes
        z.code(0b0011_0000, 8); // literal 0
        let mut left = total - 1;
        while left > 0 {
            let run = left.min(258);
            if run == 258 {
                z.code(0b1100_0101, 8); // length 258
            } else if run >= 3 {
                // Lengths 3 to 10 have codes 257 to 264 (7 bits from 0000001) and no extra bits;
                // above that, plain literals keep this short.
                if run <= 10 {
                    z.code(u32::try_from(run).unwrap() - 2, 7);
                } else {
                    for _ in 0..run {
                        z.code(0b0011_0000, 8);
                    }
                    left -= run;
                    continue;
                }
            } else {
                for _ in 0..run {
                    z.code(0b0011_0000, 8);
                }
                left -= run;
                continue;
            }
            z.code(0, 5); // distance 1
            left -= run;
        }
        z.code(0, 7); // end of block
        let mut data = z.0;
        // Adler-32 of `total` zeros: a stays 1, b grows by 1 a byte.
        let b = u32::try_from(total % 65_521).unwrap();
        data.extend_from_slice(&((b << 16) | 1).to_be_bytes());
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &data);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A small PNG that decodes to a picture far larger than any of Facet's own is refused
    /// from its header, before anything is allocated for it; pictures as large as Facet's
    /// own tallest still paste.
    #[test]
    fn a_small_png_claiming_a_huge_picture_is_not_pasted() {
        let small = zero_png(64, 48);
        let (b, format) = read_picture(|| Ok(Some(small)), || Ok(None), || Ok(None)).unwrap();
        assert_eq!((b.size.w, b.size.h, format), (64, 48, "png"));
        let huge = zero_png(16_384, 16_384);
        assert!(huge.len() < 2 << 20, "{} bytes", huge.len());
        assert_eq!(
            read_picture(|| Ok(Some(huge)), || Ok(None), || Ok(None)).err(),
            Some(PasteFailure::Invalid)
        );
        assert!(pastable(3_840, 30_000) && pastable(5_120, 30_000));
        assert!(!pastable(16_384, 16_384) && !pastable(7_680, 30_000));
    }

    #[test]
    fn replies_keep_their_own_steps() {
        let (tx, rx) = mpsc::channel();
        for n in [1, 3] {
            let tx = tx.clone();
            let reply = Reply(Some(Box::new(move |_, steps| {
                let _ = tx.send(steps.open_retries);
            })));
            reply.measured(
                Ok(()),
                PlaceSteps {
                    open_retries: n,
                    ..Default::default()
                },
            );
        }
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [1, 3]);
    }

    #[test]
    fn a_reply_answers_once() {
        let (reply, rx) = counting();
        reply.give(Ok(()));
        assert_eq!(rx.try_recv(), Ok(Ok(())));
        // Given, then dropped: no second answer.
        assert!(rx.try_recv().is_err());
    }

    /// A busy clipboard is tried again within a millisecond, and for no less long in all
    /// than the old five 20 ms waits.
    #[test]
    fn a_busy_clipboard_is_retried_soon_then_for_as_long_as_before() {
        assert!(RETRY_GAPS[0] <= Duration::from_millis(1));
        assert!(RETRY_GAPS.windows(2).all(|w| w[0] <= w[1]));
        assert!(RETRY_GAPS.iter().sum::<Duration>() >= Duration::from_millis(100));
    }

    #[test]
    fn a_reply_dropped_unanswered_reports_a_failure() {
        let (reply, rx) = counting();
        let request = Request {
            content: Payload::Direct(Content::Text(String::new())),
            ticket: ClipTicket::at_sequence(7),
            answer: reply,
            asked: Instant::now(),
            started_owner: false,
        };
        // As when the owner thread ends with the request still in its inbox.
        drop(request);
        assert!(matches!(rx.try_recv(), Ok(Err(ClipError::Win(_)))));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_packed_dib_cannot_supply_missing_pixels_from_its_colour_profile() {
        let picture = Bitmap {
            size: Size { w: 1, h: 1 },
            bgra: vec![11, 22, 33, 255],
        };
        for profile in [*b"LINK", *b"MBED"] {
            for bits in [24u16, 32] {
                let mut block = dibv5(&picture);
                block[14..16].copy_from_slice(&bits.to_le_bytes());
                if bits == 24 {
                    block[16..20].copy_from_slice(&BI_RGB.to_le_bytes());
                }
                block[56..60].copy_from_slice(&u32::from_be_bytes(profile).to_le_bytes());
                block[116..120].copy_from_slice(&16u32.to_le_bytes());
                let start = block.len() as u32;
                block[112..116].copy_from_slice(&start.to_le_bytes());
                block.extend_from_slice(&[42; 16]);
                assert_eq!(decode_dib(&block).as_ref(), Some(&picture));
                block.drain(V5_HEADER..V5_HEADER + 4);
                block[112..116].copy_from_slice(&(start - 4).to_le_bytes());
                assert!(decode_dib(&block).is_none());
            }
        }
    }

    #[test]
    fn a_dibv5_palette_can_start_with_the_same_red_green_and_blue_as_the_masks() {
        let picture = Bitmap {
            size: Size { w: 2, h: 1 },
            bgra: vec![1, 2, 3, 255, 4, 5, 6, 255],
        };
        let mut block = dibv5(&picture);
        block[32..36].copy_from_slice(&3u32.to_le_bytes());
        let masks = [RED_MASK, GREEN_MASK, BLUE_MASK];
        // Three RGBQUADs of a palette can look just like repeated masks.
        block.splice(
            V5_HEADER..V5_HEADER,
            masks.into_iter().flat_map(u32::to_le_bytes),
        );
        assert_eq!(decode_dib(&block).as_ref(), Some(&picture));
        // A widened DIB may also have an actual copy of the masks before its palette.
        block.splice(
            V5_HEADER..V5_HEADER,
            masks.into_iter().flat_map(u32::to_le_bytes),
        );
        assert_eq!(decode_dib(&block).as_ref(), Some(&picture));
    }

    /// Windows makes a CF_DIBV5 from a CF_DIB with BI_BITFIELDS by widening the header and
    /// copying the rest as it is: the DIB's three colour masks stay between the 124-byte
    /// header (which holds them too) and the pixels.
    #[test]
    fn a_dibv5_with_its_masks_after_the_header_too_is_read_past_them() {
        let mut header = [0u32; V5_HEADER / 4];
        header[..4].copy_from_slice(&[V5_HEADER as u32, 2, (-1i32) as u32, 1 | (32 << 16)]);
        header[4] = BI_BITFIELDS;
        header[5] = 8;
        header[10..13].copy_from_slice(&[RED_MASK, GREEN_MASK, BLUE_MASK]);
        let mut b: Vec<u8> = header.iter().flat_map(|f| f.to_le_bytes()).collect();
        for mask in [RED_MASK, GREEN_MASK, BLUE_MASK] {
            b.extend_from_slice(&mask.to_le_bytes());
        }
        b.extend_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        let read = picture_of(|| None, || Some(b), || None).unwrap();
        assert_eq!(read.size, Size { w: 2, h: 1 });
        assert_eq!(read.bgra, [1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn all_transparent_and_one_by_one_dibv5_round_trip() {
        for picture in [
            Bitmap::new(Size { w: 4, h: 4 }),
            Bitmap::new(Size { w: 1, h: 1 }),
            Bitmap {
                size: Size { w: 1, h: 1 },
                bgra: vec![12, 34, 56, 255],
            },
        ] {
            assert_eq!(decode_dib(&dibv5(&picture)).as_ref(), Some(&picture));
        }
    }

    #[test]
    fn a_large_24_bit_dib_decodes_in_both_orientations() {
        // A 24-bit DIB crossing SPLIT_MIN in both orientations.
        for height in [-400i32, 400] {
            let w = 700usize;
            let h = 400usize;
            let row24 = w * 3;
            let stride24 = (row24 + 3) & !3;
            let mut raw24 = vec![0u8; stride24 * h];
            for (i, b) in raw24.iter_mut().enumerate() {
                *b = (i.wrapping_mul(31) ^ (i >> 4)) as u8;
            }
            let bytes24 = dib(w as i32, height, 24, &raw24);
            let dec24 = decode_dib(&bytes24).unwrap();
            assert_eq!(
                dec24.size,
                Size {
                    w: w as u32,
                    h: h as u32
                }
            );
            for y in [0, 1, 200, h - 1] {
                let src_y = if height < 0 { y } else { h - 1 - y };
                for x in [0, 1, 3, 4, 7, w - 1] {
                    let s = src_y * stride24 + x * 3;
                    let d = (y * w + x) * 4;
                    assert_eq!(
                        &dec24.bgra[d..d + 4],
                        &[raw24[s], raw24[s + 1], raw24[s + 2], 255]
                    );
                }
            }
        }
    }

    /// Each SIMD level of each DIB row converter, called directly (so a PC without AVX2 or
    /// SSSE3 runs code these tests have run too), gives what the per-pixel definition gives.
    #[test]
    fn every_simd_level_of_every_dib_row_converter_matches_the_per_pixel_definition() {
        use crate::encode::tests::{alpha_corpus, check_rows};
        let corpus = alpha_corpus();
        let opaque = |[b, g, r, _]: [u8; 4]| [b, g, r, 255];
        check_rows(
            "straight scalar",
            &corpus,
            &copy_row_straight_scalar,
            &unpremultiply,
        );
        check_rows("straight", &corpus, &copy_row_straight, &unpremultiply);
        check_rows("opaque scalar", &corpus, &copy_row_opaque_scalar, &opaque);
        check_rows("opaque", &corpus, &copy_row_opaque, &opaque);
        check_rows(
            "premul scalar",
            &corpus,
            &copy_row_premultiplied_scalar,
            &premultiply,
        );
        check_rows("premul", &corpus, &copy_row_premultiplied, &premultiply);
        #[cfg(target_arch = "x86_64")]
        {
            // SAFETY: SSE2 is part of x86_64.
            let f = |s: &[u8], d: &mut [u8]| unsafe { copy_row_opaque_sse2(s, d) };
            check_rows("opaque sse2", &corpus, &f, &opaque);
            if std::arch::is_x86_feature_detected!("ssse3") {
                // SAFETY: SSSE3 is there (checked above).
                let f = |s: &[u8], d: &mut [u8]| unsafe { copy_row_straight_ssse3(s, d) };
                check_rows("straight ssse3", &corpus, &f, &unpremultiply);
                // SAFETY: as above.
                let f = |s: &[u8], d: &mut [u8]| unsafe { copy_row_premultiplied_ssse3(s, d) };
                check_rows("premul ssse3", &corpus, &f, &premultiply);
            }
            if std::arch::is_x86_feature_detected!("avx2") {
                // SAFETY: AVX2 is there (checked above).
                let f = |s: &[u8], d: &mut [u8]| unsafe { copy_row_straight_avx2(s, d) };
                check_rows("straight avx2", &corpus, &f, &unpremultiply);
                // SAFETY: as above.
                let f = |s: &[u8], d: &mut [u8]| unsafe { copy_row_opaque_avx2(s, d) };
                check_rows("opaque avx2", &corpus, &f, &opaque);
                // SAFETY: as above.
                let f = |s: &[u8], d: &mut [u8]| unsafe { copy_row_premultiplied_avx2(s, d) };
                check_rows("premul avx2", &corpus, &f, &premultiply);
            }
        }

        // 24-bit rows: 3 bytes in, 4 out.
        type Row = fn(&[u8], &mut [u8]);
        let mut levels: Vec<(&str, Row)> = vec![
            ("scalar", bgr_to_bgra_opaque_scalar),
            ("dispatch", bgr_to_bgra_opaque),
        ];
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("ssse3") {
            fn bgr_ssse3(s: &[u8], d: &mut [u8]) {
                // SAFETY: the caller checked for SSSE3.
                unsafe { bgr_to_bgra_opaque_ssse3(s, d) }
            }
            levels.push(("ssse3", bgr_ssse3));
        }
        for (name, f) in levels {
            for (start, len) in (0..=70).map(|l| (l * 13, l)).chain([(0, corpus.len() / 3)]) {
                // A row as the DIB has it: exactly `3 len` bytes, nothing after them.
                let src = &corpus[start * 3..(start + len) * 3];
                let mut got = vec![0xA5; len * 4];
                f(src, &mut got);
                let want: Vec<u8> = src
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|&[b, g, r]| [b, g, r, 255])
                    .collect();
                assert_eq!(got, want, "bgr to bgra {name}: len {len}");
            }
        }
    }

    /// A 32-bit DIB large enough to be shared among the copy helpers, with alpha (straight,
    /// every value) and without, both ways up: every pixel is what the definition gives.
    #[test]
    fn a_large_32_bit_dib_decodes_every_pixel_like_the_definition() {
        let (w, h) = (700usize, 400usize);
        let corpus = crate::encode::tests::alpha_corpus();
        let raw: Vec<u8> = corpus.iter().copied().cycle().take(w * h * 4).collect();
        let no_alpha: Vec<u8> = raw
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[b, g, r, _]| [b, g, r, 0])
            .collect();
        for height in [-(h as i32), h as i32] {
            for (pixels, with_alpha) in [(&raw[..], true), (&no_alpha[..], false)] {
                let got = decode_dib(&dib(w as i32, height, 32, pixels)).unwrap();
                for y in 0..h {
                    let from = if height < 0 { y } else { h - 1 - y };
                    let src = &pixels[from * w * 4..(from + 1) * w * 4];
                    let dst = &got.bgra[y * w * 4..(y + 1) * w * 4];
                    for (d, &s) in dst.as_chunks::<4>().0.iter().zip(src.as_chunks::<4>().0) {
                        let want = if with_alpha {
                            premultiply(s)
                        } else {
                            [s[0], s[1], s[2], 255]
                        };
                        assert_eq!(*d, want, "height {height} alpha {with_alpha} row {y}");
                    }
                }
            }
        }
    }

    #[test]
    fn late_stop_before_publish_discards_png_and_leaves_shared_empty() {
        let stop = AtomicBool::new(true);
        let shared = ClipPng(Arc::new(OnceLock::new()));
        let (tx, rx) = mpsc::sync_channel(1);
        publish_png(Some(Arc::new(vec![1, 2, 3, 4])), &stop, &shared, tx);
        assert!(
            shared.get().is_none(),
            "stopped PNG must not populate shared"
        );
        assert_eq!(rx.recv().unwrap(), None, "stopped PNG must reply None");
    }
}
