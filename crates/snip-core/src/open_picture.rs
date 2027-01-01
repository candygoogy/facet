//! Opening an existing picture file or clipboard picture in Core's editor.
//!
//! Kept in its own module so Core's `app.rs` stays clean while other jobs edit it.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};
use std::time::{Duration, Instant};

use snip_geometry::Bitmap;
use snip_ipc::{Client, OpenFailure, Reply};
use snip_output::OpenError;
use snip_output::clipboard::{PasteFailure, Pasted, paste_for_open};
use tracing::{info, warn};

use crate::app::{AppHandle, CountedWork};
use crate::editor_window::EditorSource;

/// A copied file has the same source as Open. Only raw clipboard pixels are a paste.
pub(crate) type OpenedPicture = (Arc<Bitmap>, EditorSource, Option<Arc<str>>);

/// Maximum time Core spends opening a picture for an IPC caller before giving up, leaving a
/// 1 s margin inside Home's and the CLI's 30 s pipe timeout so nothing opens after the caller
/// already gave up.
pub(crate) const OPEN_BUDGET: Duration = Duration::from_secs(29);
/// Refusal reason returned when an IPC picture open exceeds [`OPEN_BUDGET`] or the caller
/// disconnected before the editor opened.
pub(crate) const OPEN_TIMED_OUT: &str = "Opening took too long";
/// Refusal reason returned when Core's UI thread cannot accept the open request in time.
const CLOSING: &str = "Facet is busy or closing";
/// Home's retry hint, without the final stop as on other problem toasts.
pub(crate) const OPEN_BUSY: &str = "Facet is busy right now. Try again in a moment";

/// A slow read can outlive its caller. Never queue another open behind it or
/// allocate two large pictures at once, including during cold start.
static DECODE_GATE: Mutex<()> = Mutex::new(());

fn try_decode(gate: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match gate.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// Refuse UNC paths on paste before Windows normalises mixed separators.
pub(crate) fn is_unc_path(path: &Path) -> bool {
    match path.as_os_str().as_encoded_bytes() {
        [b'\\', b'\\', b'?' | b'.', b'\\', rest @ ..]
        | [b'\\' | b'/', b'?', b'?', b'\\' | b'/', rest @ ..] => {
            rest.get(..3)
                .is_some_and(|s| s.eq_ignore_ascii_case(b"UNC"))
                && matches!(rest.get(3), Some(b'\\' | b'/'))
        }
        [b'\\' | b'/', b'\\' | b'/', ..] => true,
        _ => false,
    }
}

/// Maps `snip_output::OpenError` into the IPC `OpenFailure` sent back to Home or the CLI.
pub(crate) fn map_open_error(error: OpenError) -> OpenFailure {
    match error {
        OpenError::UnsupportedKind => OpenFailure::UnsupportedKind,
        OpenError::MissingWebpCodec => OpenFailure::MissingWebpCodec,
        OpenError::NotFound => OpenFailure::NotFound,
        OpenError::Unavailable => OpenFailure::Unavailable,
        OpenError::Broken => OpenFailure::Broken,
        OpenError::TooLarge { width, height } => OpenFailure::TooLarge { width, height },
    }
}

/// Reads and decodes `path` off Core's UI thread, serialized through [`DECODE_GATE`].
pub(crate) fn read_picture_file(path: &Path) -> Result<OpenedPicture, OpenFailure> {
    let _guard = try_decode(&DECODE_GATE).ok_or(OpenFailure::Unavailable)?;
    // The IPC server catches a failed decoder for warm opens. A cold launch has no caller.
    snip_win::catch_panic(|| read_picture_file_unlocked(path)).unwrap_or_else(|_| {
        warn!("open: picture decoder panicked");
        Err(OpenFailure::Unavailable)
    })
}

fn read_picture_file_unlocked(path: &Path) -> Result<OpenedPicture, OpenFailure> {
    let started = std::time::Instant::now();
    match snip_output::open_picture(path) {
        Ok(bitmap) => {
            info!(
                w = bitmap.size.w,
                h = bitmap.size.h,
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "open: picture decoded"
            );
            Ok((
                Arc::new(bitmap),
                EditorSource::Artwork,
                crate::sharing::leaf(path),
            ))
        }
        Err(err) => {
            warn!(
                ?err,
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "open: picture refused"
            );
            Err(map_open_error(err))
        }
    }
}

/// Reads and decodes a picture from the clipboard off Core's UI thread (caller holds
/// [`DECODE_GATE`]).
///
/// Reads only image data (`PNG`, `CF_DIBV5`, `CF_DIB`) or a single local picture file
/// copied in Explorer (`CF_HDROP`, never a UNC network path). Never reads `CF_UNICODETEXT`,
/// so pasted URLs or UNC paths never cause any network access.
pub(crate) fn read_clipboard_picture_unlocked(
    paste: impl FnOnce() -> Result<Pasted, PasteFailure>,
) -> Result<OpenedPicture, OpenFailure> {
    let started = Instant::now();
    match paste() {
        Ok(Pasted::Image(bitmap, format)) => {
            info!(
                format,
                w = bitmap.size.w,
                h = bitmap.size.h,
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "open: clipboard picture decoded"
            );
            Ok((Arc::new(bitmap), EditorSource::Paste, None))
        }
        Ok(Pasted::File(path))
            if !is_unc_path(&path) && snip_output::supported_extension(&path) =>
        {
            read_picture_file_unlocked(&path)
        }
        Ok(Pasted::File(_)) | Err(PasteFailure::Empty) => Err(OpenFailure::NoClipboardPicture),
        Err(PasteFailure::Invalid) => Err(OpenFailure::Broken),
        Err(PasteFailure::Busy | PasteFailure::Read) => Err(OpenFailure::Unavailable),
        Err(PasteFailure::Changed) => Err(OpenFailure::ClipboardChanged),
    }
}

/// Serves `Request::OpenPicture`: decodes `path` off Core's UI thread and opens the editor
/// only if the caller is still connected and within [`OPEN_BUDGET`].
pub(crate) fn serve_open_picture(app: &AppHandle, path: &Path, peer: Option<Client>) -> Reply {
    serve_open_with(app, peer, Instant::now() + OPEN_BUDGET, || {
        read_picture_file_unlocked(path)
    })
}

/// Serves `Request::OpenClipboard`: reads the clipboard picture off Core's UI thread and
/// opens the editor only if the caller is still connected and within [`OPEN_BUDGET`].
pub(crate) fn serve_open_clipboard(app: &AppHandle, sequence: u32, peer: Option<Client>) -> Reply {
    serve_open_with(app, peer, Instant::now() + OPEN_BUDGET, || {
        read_clipboard_picture_unlocked(|| paste_for_open(sequence))
    })
}

pub(crate) fn serve_open_with<F>(
    app: &AppHandle,
    peer: Option<Client>,
    deadline: Instant,
    decode: F,
) -> Reply
where
    F: FnOnce() -> Result<OpenedPicture, OpenFailure>,
{
    // Accept on Core's thread, in order with PrepareUpdate. The counter belongs
    // to that thread. Hold it here through decode and the editor's reply.
    let Some(_opening) = app.call_within(
        |_| CountedWork::picture(),
        deadline.saturating_duration_since(Instant::now()),
    ) else {
        return Reply::Refused {
            reason: CLOSING.to_owned(),
        };
    };
    let still_waiting =
        Arc::new(move || Instant::now() < deadline && peer.as_ref().is_none_or(Client::connected));
    serve_open_inner(
        &DECODE_GATE,
        deadline,
        still_waiting,
        decode,
        move |(bitmap, source, name), remaining, check| match app.call_within(
            move |a| {
                if !check() {
                    return Err(None);
                }
                let bitmap = bitmap.upgrade().ok_or(None)?;
                a.open_picture_while((bitmap, source, name), &*check)
                    .map_err(|e| check().then_some(e))
            },
            remaining,
        ) {
            Some(Ok(())) => Reply::Ok,
            Some(Err(None)) => Reply::Refused {
                reason: OPEN_TIMED_OUT.to_owned(),
            },
            Some(Err(Some(e))) => {
                warn!("open: cannot open the editor: {e}");
                Reply::Refused {
                    reason: CLOSING.to_owned(),
                }
            }
            None => Reply::Refused {
                reason: if Instant::now() >= deadline {
                    OPEN_TIMED_OUT.to_owned()
                } else {
                    CLOSING.to_owned()
                },
            },
        },
    )
}

/// Core logic for bounded, serialized picture opening, separated from [`AppHandle`] for
/// deterministic unit tests of timeout, caller-disconnect and single-decode serialization.
fn serve_open_inner<W, D, O>(
    gate: &Mutex<()>,
    deadline: Instant,
    still_waiting: Arc<W>,
    decode: D,
    open_editor: O,
) -> Reply
where
    W: Fn() -> bool + Send + Sync + 'static,
    D: FnOnce() -> Result<OpenedPicture, OpenFailure>,
    O: FnOnce((Weak<Bitmap>, EditorSource, Option<Arc<str>>), Duration, Arc<W>) -> Reply,
{
    if !still_waiting() {
        return Reply::Refused {
            reason: OPEN_TIMED_OUT.to_owned(),
        };
    }
    let Some(_guard) = try_decode(gate) else {
        return Reply::Refused {
            reason: CLOSING.to_owned(),
        };
    };
    let (bitmap, source, name) = match decode() {
        Ok(bitmap) => bitmap,
        Err(error) => return Reply::OpenFailed { error },
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() || !still_waiting() {
        return Reply::Refused {
            reason: OPEN_TIMED_OUT.to_owned(),
        };
    }
    // Keep the pixels on the waiting thread. A timed-out UI call can stay queued
    // indefinitely, but call_within waits for any call that actually starts.
    open_editor(
        (Arc::downgrade(&bitmap), source, name),
        remaining,
        still_waiting,
    )
}

/// Formats `n` with commas (e.g. `30,000`).
pub(crate) fn format_commas(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Console message for `facet open <file>` when Core reports `OpenFailure`.
pub fn cli_error_message(path: &Path, error: &OpenFailure) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    match error {
        OpenFailure::UnsupportedKind => {
            format!("Facet can't open {name}. It opens PNG, JPG, BMP and WebP pictures.")
        }
        OpenFailure::MissingWebpCodec => {
            format!("Facet can't open {name}. WebP pictures need Windows' WebP Image Extension.")
        }
        OpenFailure::NotFound => {
            format!("Couldn't open {name}. The file isn't there.")
        }
        OpenFailure::Unavailable => format!("Couldn't read {name}. Try again in a moment."),
        OpenFailure::ClipboardChanged => "The clipboard changed. Paste again.".to_owned(),
        OpenFailure::Broken => {
            format!("Couldn't open {name}. The file is damaged or isn't a picture.")
        }
        OpenFailure::TooLarge { width, height } => format!(
            "{name} is too large to open. It is {} x {} pixels. Make it smaller, then try again.",
            format_commas(*width),
            format_commas(*height),
        ),
        OpenFailure::NoClipboardPicture => "There's no picture on the clipboard.".to_owned(),
    }
}

/// Finish a cold start on the UI thread, returning the problem toast on failure.
pub(crate) fn finish_cold_open(
    decoded: Result<OpenedPicture, OpenFailure>,
    open_editor: impl FnOnce(OpenedPicture) -> Result<(), snip_win::WinError>,
) -> Result<(), &'static str> {
    let bitmap = decoded.map_err(open_error_toast)?;
    open_editor(bitmap).map_err(|e| {
        warn!("open: cannot open the editor: {e}");
        OPEN_BUSY
    })
}

fn open_error_toast(error: OpenFailure) -> &'static str {
    match error {
        OpenFailure::UnsupportedKind => "Facet can\u{2019}t open this kind of file",
        OpenFailure::MissingWebpCodec => "WebP pictures need Windows\u{2019} WebP Image Extension",
        OpenFailure::NotFound => "The file isn\u{2019}t there",
        OpenFailure::Unavailable => "Couldn\u{2019}t read the picture. Try again in a moment",
        OpenFailure::ClipboardChanged => "The clipboard changed. Paste again",
        OpenFailure::Broken => "The file is damaged or isn\u{2019}t a picture",
        OpenFailure::TooLarge { .. } => "That picture is too large to open",
        OpenFailure::NoClipboardPicture => "There\u{2019}s no picture on the clipboard",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cold_open_reports_a_failed_editor_and_preserves_read_errors() {
        let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 }));
        let failed = finish_cold_open(Ok((picture, EditorSource::Artwork, None)), |_| {
            Err(snip_win::WinError::new("editor unavailable", 1))
        });
        assert_eq!(
            failed,
            Err("Facet is busy right now. Try again in a moment")
        );
        assert_eq!(
            finish_cold_open(Err(OpenFailure::NotFound), |_| unreachable!()),
            Err("The file isn\u{2019}t there")
        );
    }

    #[test]
    fn detects_unc_paths_and_allows_local_paths() {
        for unc in [
            r"\\server\share\pic.png",
            r"//server/share/pic.png",
            r"\/server\share\pic.png",
            r"/\server/share/pic.png",
            r"\\?\UNC\server\share\pic.png",
            r"//?/UNC/server/share/pic.png",
            r"\\?\uNc/server\share\pic.png",
            r"\??\UNC\server\share\pic.png",
            r"\\.\unc\server\share\pic.png",
        ] {
            assert!(is_unc_path(Path::new(unc)), "{unc}");
        }
        for local in [
            r"C:\Users\me\Pictures\a.png",
            r"D:\Photos\b.webp",
            r"\\?\C:\Users\me\Pictures\long.png",
            r"relative\photo.jpg",
        ] {
            assert!(!is_unc_path(Path::new(local)), "{local}");
        }
    }

    #[test]
    fn formats_cli_messages_cleanly() {
        let p = Path::new(r"D:\Photos\Poster.webp");
        assert_eq!(
            cli_error_message(
                p,
                &OpenFailure::TooLarge {
                    width: 30_000,
                    height: 20_000
                }
            ),
            "Poster.webp is too large to open. It is 30,000 x 20,000 pixels. Make it smaller, then try again."
        );
        assert_eq!(
            cli_error_message(Path::new("Notes.txt"), &OpenFailure::UnsupportedKind),
            "Facet can't open Notes.txt. It opens PNG, JPG, BMP and WebP pictures."
        );
        assert_eq!(
            cli_error_message(Path::new("Cut off.jpg"), &OpenFailure::Broken),
            "Couldn't open Cut off.jpg. The file is damaged or isn't a picture."
        );
        assert_eq!(
            cli_error_message(Path::new("gone.png"), &OpenFailure::NotFound),
            "Couldn't open gone.png. The file isn't there."
        );
    }

    #[test]
    fn late_or_disconnected_open_never_opens_an_editor() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let gate = Mutex::new(());
        // 1. Caller disconnects while decode is running -> editor callback never runs.
        let connected = Arc::new(AtomicBool::new(true));
        let opened = Arc::new(AtomicBool::new(false));
        let connected_for_decode = Arc::clone(&connected);
        let opened_for_cb = Arc::clone(&opened);
        let reply = serve_open_inner(
            &gate,
            Instant::now() + Duration::from_secs(10),
            Arc::new(move || connected.load(Ordering::Acquire)),
            move || {
                // Simulate Home timing out and closing the pipe while Core was decoding.
                connected_for_decode.store(false, Ordering::Release);
                Ok((
                    Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 })),
                    EditorSource::Artwork,
                    None,
                ))
            },
            move |_, _, _| {
                opened_for_cb.store(true, Ordering::Release);
                Reply::Ok
            },
        );
        assert_eq!(
            reply,
            Reply::Refused {
                reason: OPEN_TIMED_OUT.to_owned()
            }
        );
        assert!(
            !opened.load(Ordering::Acquire),
            "editor must never open after caller disconnected"
        );

        // 2. Deadline already expired -> neither decode nor editor runs.
        let decoded = Arc::new(AtomicBool::new(false));
        let decoded_for_cb = Arc::clone(&decoded);
        let opened2 = Arc::new(AtomicBool::new(false));
        let opened2_for_cb = Arc::clone(&opened2);
        let past = Instant::now() - Duration::from_millis(1);
        let reply2 = serve_open_inner(
            &gate,
            past,
            Arc::new(move || Instant::now() < past),
            move || {
                decoded_for_cb.store(true, Ordering::Release);
                Ok((
                    Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 })),
                    EditorSource::Artwork,
                    None,
                ))
            },
            move |_, _, _| {
                opened2_for_cb.store(true, Ordering::Release);
                Reply::Ok
            },
        );
        assert_eq!(
            reply2,
            Reply::Refused {
                reason: OPEN_TIMED_OUT.to_owned()
            }
        );
        assert!(!decoded.load(Ordering::Acquire));
        assert!(!opened2.load(Ordering::Acquire));
    }

    #[test]
    fn a_timed_out_open_releases_its_picture_while_still_queued() {
        let picture = Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 }));
        let pixels = Arc::downgrade(&picture);
        let mut queued = None;
        serve_open_inner(
            &Mutex::new(()),
            Instant::now() + OPEN_BUDGET,
            Arc::new(|| true),
            || Ok((picture, EditorSource::Artwork, None)),
            |(pending, _, _), _, _| {
                assert!(Weak::ptr_eq(&pending, &pixels));
                assert!(pending.upgrade().is_some(), "still waiting for the UI");
                queued = Some(pending);
                Reply::Refused {
                    reason: OPEN_TIMED_OUT.to_owned(),
                }
            },
        );
        assert!(queued.is_some());
        assert_eq!(pixels.strong_count(), 0);
    }

    #[test]
    fn a_stalled_decode_refuses_the_next_open_until_it_finishes() {
        let gate = Mutex::new(());
        let holder = try_decode(&gate).unwrap();
        let reply = serve_open_inner(
            &gate,
            Instant::now() + OPEN_BUDGET,
            Arc::new(|| true),
            || Err(OpenFailure::Broken),
            |_, _, _| Reply::Ok,
        );
        assert_eq!(
            reply,
            Reply::Refused {
                reason: CLOSING.to_owned()
            }
        );
        drop(holder);
        assert!(try_decode(&gate).is_some());
    }
}
