//! The Windows notification after a capture: what
//! it says, the captures a click can still open, and the worker that shows it.
//!
//! Nothing here runs on the capture's path: the UI thread only hands a [`Notice`] to the
//! worker (a channel send), after the picture is on the clipboard and the overlay no longer
//! needs the thread. The worker makes the small picture, writes it, builds the XML and asks
//! Windows to show it.

use crate::app::ms_since;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use snip_geometry::{Bitmap, Size};
use snip_output::ClipPng;
use snip_render::{
    MARKUP_AND_SHARE, PICTURE_DESCRIPTION, PreviewNote, SAVE_ELSEWHERE, ToastKind, preview_lines,
    thumbnail,
};
use snip_win::notification::{
    ACCEPTS_NOTIFICATIONS, ClickSink, Shown, ToastText, Toasts, toast_xml, user_notification_state,
};
use tracing::{info, warn};

/// How many captures a click on their notification can still open. The newest holds its
/// picture whole (a whole 4K screen is 33 MB), the older ones only a PNG of it
/// ([`Kept::picture`]); the notification of one that goes is removed from the notification
/// centre, so no notification is left that opens nothing.
pub(crate) const KEPT: usize = 3;
/// The notification's picture (a design choice): 2:1, as Windows shows
/// a picture across the top, in pixels: a notification is 364 DIPs wide, twice that covers
/// 200 % scaling. The capture sits inside it, never enlarged, with rounded corners and a soft
/// shadow, on transparency (the notification's own background shows around it).
pub(crate) const HERO: Size = Size { w: 728, h: 364 };
/// The space kept around the capture in [`HERO`], in pixels: at the sides, above, and below
/// (more, for the shadow's drop).
const HERO_SIDE: u32 = 10;
const HERO_TOP: u32 = 8;
const HERO_BOTTOM: u32 = 16;
/// The capture's corner radius in [`HERO`], in pixels.
const HERO_RADIUS: f32 = 14.0;
/// The shadow: its drop, its blur radius (three box passes, about 12 px of spread, inside
/// the margins) and its strength (0-255).
const SHADOW_DROP: u32 = 4;
const SHADOW_BLUR: usize = 4;
const SHADOW_ALPHA: f32 = 90.0;
/// The folder of the pictures, in the data folder.
const FOLDER: &str = "notifications";
/// How long Core's exit waits for the worker to clear snip's notifications.
const EXIT_WAIT: Duration = Duration::from_millis(500);
/// How long a notification waits for Windows to accept notifications again: while the
/// overlay (a full-screen window) is still on screen, Windows files a notification away
/// without a banner (seen 2026-11-29). Past this it is shown anyway (over a full-screen game
/// Windows keeps it in the notification centre, as Snipping Tool's).
const QUIET_WAIT: Duration = Duration::from_millis(1000);
/// How often Windows is asked meanwhile.
const QUIET_POLL: Duration = Duration::from_millis(10);
/// How long a banner stays on screen when Windows' setting cannot be read (its default).
const BANNER_SECONDS: u32 = 5;
/// Added to the banner's time on screen: its slide in, and a pointer resting on it a little.
const BANNER_MARGIN: Duration = Duration::from_secs(1);

/// The notifications shown lately, newest last, whose banner may still be on screen: a
/// capture that starts takes them off it ([`Banners::take_on_screen`]), as Windows shows
/// banners above the overlay. Each is taken once, and never after its time on screen, when
/// it is in the notification centre already: only the banner goes, the entry stays.
struct Banners<T> {
    shown: Vec<(u64, Instant, T)>,
}

impl<T> Banners<T> {
    fn new() -> Self {
        Banners { shown: Vec::new() }
    }

    /// The notification of `capture` was shown at `at`, replacing one of the same capture.
    fn shown(&mut self, capture: u64, at: Instant, t: T) {
        self.forget(capture);
        self.shown.push((capture, at, t));
    }

    /// The notification of `capture` was removed.
    fn forget(&mut self, capture: u64) {
        self.shown.retain(|(c, _, _)| *c != capture);
    }

    /// Those whose banner may still be on screen at `now`, a banner staying `stays`, with
    /// when each was shown; every one is forgotten, those past their time too.
    fn take_on_screen(&mut self, now: Instant, stays: Duration) -> Vec<(u64, Instant, T)> {
        std::mem::take(&mut self.shown)
            .into_iter()
            .filter(|(_, at, _)| now.saturating_duration_since(*at) < stays)
            .collect()
    }
}

/// What a click on a notification asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Click {
    /// The body or "Mark up": the editor on the capture.
    Open,
    /// "Save elsewhere", after a failed save.
    SaveElsewhere,
    /// A recording's body (and Enter on it): the clip in the player.
    Clip,
    /// A recording's "Open folder": Explorer, the clip selected.
    Folder,
    /// A recording's "Copy": the clip's file on the clipboard.
    CopyFile,
}

impl Click {
    fn word(self) -> &'static str {
        match self {
            Click::Open => "open",
            Click::SaveElsewhere => "save",
            Click::Clip => "clip",
            Click::Folder => "folder",
            Click::CopyFile => "copyfile",
        }
    }
}

// A recording's notification uses its corner card's words, shorter where the card has
// room and a notification has not.
use snip_render::{CLIP_COPY, ClipWarning, clip_saved_lines};
/// What the picture of a recording's notification is.
const CLIP_PICTURE_DESCRIPTION: &str = "Screen recording";
/// A recording's notification button for the folder (Snipping Tool's
/// `OpenAutoSaveFolderSettingsButton`): the card's "Open screen recordings folder" does not
/// fit half a notification's width on one line.
const CLIP_OPEN_FOLDER: &str = "Open folder";

/// What a recording's notification is about, instead of a capture's picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipNotice {
    /// The clip is saved: its file, and its thumbnail's file when one was made.
    Saved {
        /// The clip.
        path: PathBuf,
        /// The thumbnail (a PNG in the data folder).
        thumbnail: Option<PathBuf>,
        /// What went wrong while it recorded: said instead of "Screen recording saved",
        /// the actions kept.
        warning: Option<ClipWarning>,
    },
    /// The recording ended with a message, and no button.
    Message {
        /// The first line.
        title: &'static str,
        /// The second.
        line: &'static str,
    },
}

impl ClipNotice {
    /// Its title as a toast, for where Windows shows no banner.
    pub(crate) fn toast(&self, auto_save: bool) -> (ToastKind, &'static str) {
        match self {
            ClipNotice::Saved { warning: None, .. } => {
                (ToastKind::Done, clip_saved_lines(auto_save).0)
            }
            ClipNotice::Saved {
                warning: Some(ClipWarning { title, .. }),
                ..
            }
            | ClipNotice::Message { title, .. } => (ToastKind::Problem, title),
        }
    }
}

/// The arguments a click hands back: `<open|save>:<session>:<capture>`. The session names
/// this run of Core, so a notification left from an earlier run never opens a capture of
/// this one that happens to have the same number.
pub(crate) fn launch_args(session: &str, capture: u64, click: Click) -> String {
    format!("{}:{session}:{capture}", click.word())
}

/// Reads [`launch_args`]; `None` for anything else. The text comes from Windows (any
/// program could start snip's activator), so this never panics.
pub(crate) fn parse_launch(args: &str) -> Option<(&str, u64, Click)> {
    let mut parts = args.trim().splitn(3, ':');
    let click = match parts.next()? {
        "open" => Click::Open,
        "save" => Click::SaveElsewhere,
        "clip" => Click::Clip,
        "folder" => Click::Folder,
        "copyfile" => Click::CopyFile,
        _ => return None,
    };
    let session = parts.next().filter(|s| !s.is_empty())?;
    let capture = parts.next()?.parse().ok()?;
    Some((session, capture, click))
}

/// What a notification is about.
pub struct Notice {
    /// Dropping an unsubmitted error gives the offer back to Core.
    pub(crate) receipt: Option<Receipt>,
    /// The capture's number.
    pub capture: u64,
    /// What the card would say.
    pub note: PreviewNote,
    /// Auto-save was on for it. For a recording's notice: off when the clip went to the
    /// clipboard instead of the recordings folder (`[recording] auto_save` off).
    pub auto_save: bool,
    /// The picture copied.
    pub picture: Arc<Bitmap>,
    /// When the picture reached the clipboard, for the log; only the first notification of
    /// a capture has it.
    pub copied_at: Option<Instant>,
    /// A recording's notice: then `capture` is its number, and `note` and `picture` are not
    /// used.
    pub clip: Option<ClipNotice>,
}

pub(crate) struct Receipt(Option<snip_win::notification::ToastEnded>);

impl Receipt {
    #[cfg(test)]
    pub(crate) fn callback(mut self) -> snip_win::notification::ToastEnded {
        self.0.take().unwrap()
    }

    pub(crate) fn new(ended: impl Fn(bool) + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(ended)))
    }

    pub(crate) fn submitted(&mut self) {
        self.0 = None;
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        if let Some(ended) = self.0.take() {
            ended(false);
        }
    }
}

/// The picture of `n`'s notification as a PNG, empty for none. The notice of a failure has
/// none, a clip's neither: what failed may be the very drawing that covers a part of a capture.
fn notice_png(n: &Notice) -> Vec<u8> {
    match &n.clip {
        None if matches!(
            n.note,
            PreviewNote::CopyFailed
                | PreviewNote::SavedAfterCopyFailure
                | PreviewNote::SaveFailed { .. }
        ) =>
        {
            Vec::new()
        }
        None => hero_png(&hero_picture(&n.picture)),
        // The helper's thumbnail, framed as a capture's picture is, with a play badge.
        Some(ClipNotice::Saved {
            thumbnail: Some(t),
            warning: None,
            ..
        }) => std::fs::read(t)
            .ok()
            .and_then(|b| snip_output::encode::decode_png(&b))
            .map(|b| {
                let mut hero = hero_picture(&b);
                draw_play_badge(&mut hero);
                hero_png(&hero)
            })
            .unwrap_or_default(),
        Some(_) => Vec::new(),
    }
}

/// The toast XML for `n`, from the run `session`, with the picture file `image` (none when
/// it could not be written): the card's two lines, the picture, and
/// "Mark up" ("Save elsewhere" first after a failed save, as on the card). A saved
/// recording: its title alone (a warning or auto-save off add their line), the picture
/// (its play badge says a click plays it), Copy and Open folder (only Copy with auto-save
/// off). Pure.
pub(crate) fn notice_xml(n: &Notice, session: &str, image: Option<&Path>) -> String {
    match &n.clip {
        Some(ClipNotice::Saved { warning, .. }) => {
            let open = launch_args(session, n.capture, Click::Clip);
            let folder = launch_args(session, n.capture, Click::Folder);
            let copy = launch_args(session, n.capture, Click::CopyFile);
            let (title, message) = match warning {
                Some(w) => (w.title, w.line),
                // Saved: the title says it all (the card's line explains a setting).
                None if n.auto_save => (clip_saved_lines(true).0, ""),
                None => clip_saved_lines(false),
            };
            // The body opens the clip, so no button does. Auto-save off: the clip was
            // copied, never saved, so there is no folder to open.
            let buttons: &[(&str, &str)] = if n.auto_save {
                &[(CLIP_COPY, &copy), (CLIP_OPEN_FOLDER, &folder)]
            } else {
                &[(CLIP_COPY, &copy)]
            };
            return toast_xml(&ToastText {
                launch: &open,
                title,
                message,
                image: image.map(|p| (p, CLIP_PICTURE_DESCRIPTION)),
                buttons,
            });
        }
        Some(ClipNotice::Message { title, line }) => {
            return toast_xml(&ToastText {
                launch: "",
                title,
                message: line,
                image: None,
                buttons: &[],
            });
        }
        None => {}
    }
    let (title, message) = preview_lines(&n.note, n.auto_save);
    let open = launch_args(session, n.capture, Click::Open);
    let save = launch_args(session, n.capture, Click::SaveElsewhere);
    let mut buttons: Vec<(&str, &str)> = Vec::with_capacity(2);
    if matches!(n.note, PreviewNote::SaveFailed { .. }) {
        buttons.push((SAVE_ELSEWHERE, &save));
    }
    buttons.push((MARKUP_AND_SHARE, &open));
    toast_xml(&ToastText {
        launch: &open,
        title,
        message,
        image: image.map(|p| (p, PICTURE_DESCRIPTION)),
        buttons: &buttons,
    })
}

/// Where the picture of `capture` goes: `<data>\notifications\<session>-<capture>.png`. A
/// name of its own for each capture, as Windows may keep a picture by its address.
pub(crate) fn picture_path(data_dir: &Path, session: &str, capture: u64) -> PathBuf {
    data_dir
        .join(FOLDER)
        .join(format!("{session}-{capture}.png"))
}

/// An owned source for one click. It stays valid even after eviction.
#[derive(Clone)]
pub(crate) enum Picture {
    /// The picture itself.
    Whole(Arc<Bitmap>),
    /// A worker can wait for compression and recover the original or decode its PNG.
    Decode(Decode),
}

impl Picture {
    /// The picture, decoded on this thread if need be.
    pub(crate) fn get(&self) -> Option<Arc<Bitmap>> {
        match self {
            Picture::Whole(p) => Some(Arc::clone(p)),
            Picture::Decode(d) => d.run(),
        }
    }
}

/// A kept capture to recover off Core ([`Decode::run`]).
#[derive(Clone)]
pub(crate) struct Decode {
    capture: u64,
    from: Source,
}

#[derive(Clone)]
enum Source {
    /// The encoder publishes either its PNG or the original picture on failure.
    Encoding(Arc<OnceLock<EncodedPicture>>),
    Png(Arc<Vec<u8>>),
    File(PathBuf),
}

type EncodedPicture = Result<Vec<u8>, Arc<Bitmap>>;

impl Decode {
    /// The picture decoded. `None` (logged) when it no longer decodes (its saved file was
    /// deleted or changed into something else).
    pub(crate) fn run(&self) -> Option<Arc<Bitmap>> {
        let decoded = match &self.from {
            Source::Encoding(result) => match result.wait() {
                Ok(png) => snip_output::encode::decode_png(png),
                Err(whole) => return Some(Arc::clone(whole)),
            },
            Source::Png(png) => snip_output::encode::decode_png(png),
            Source::File(path) => std::fs::read(path)
                .ok()
                .and_then(|b| snip_output::encode::decode_png(&b)),
        };
        if decoded.is_none() {
            warn!(
                capture = self.capture,
                "notification: its picture no longer decodes"
            );
        }
        decoded.map(Arc::new)
    }
}

/// A capture a click on its notification can still open.
pub(crate) struct Kept {
    pub(crate) parts: crate::overlay_window::Retained,
    pub(crate) id: u64,
    /// Where to warn if Windows returns a failed save and no card can show.
    pub(crate) warning_area: Option<snip_geometry::Rect>,
    picture: Picture,
    /// The file it was saved to, once it was.
    pub(crate) saved: Option<PathBuf>,
    /// The corner card may show for it (not a game's instant capture): the card stands in
    /// for a notification Windows refused.
    pub(crate) corner_card: bool,
    /// The clipboard's PNG of the picture, once made: an older capture holds it instead of
    /// encoding its picture again ([`Kept::let_go`]).
    clip_png: ClipPng,
}

impl Kept {
    pub(crate) fn pin(id: u64, png: Arc<Vec<u8>>, area: snip_geometry::Rect) -> Self {
        Self {
            id,
            parts: None,
            warning_area: Some(area),
            picture: Picture::Decode(Decode {
                capture: id,
                from: Source::Png(png),
            }),
            saved: None,
            corner_card: true,
            clip_png: ClipPng::default(),
        }
    }

    pub(crate) fn new(
        id: u64,
        picture: Arc<Bitmap>,
        saved: Option<PathBuf>,
        corner_card: bool,
    ) -> Kept {
        Kept {
            id,
            parts: None,
            warning_area: None,
            picture: Picture::Whole(picture),
            saved,
            corner_card,
            clip_png: ClipPng::default(),
        }
    }

    /// The same, taking the clipboard's PNG of the picture when it is made
    /// ([`snip_output::copy_image_timed`]).
    pub(crate) fn with_clip_png(mut self, png: ClipPng) -> Kept {
        self.clip_png = png;
        self
    }

    /// Only workers wait for an in-progress encode, including on repeated clicks.
    pub(crate) fn picture(&self) -> Picture {
        self.picture.clone()
    }

    /// Lets the whole picture go now that a newer capture is kept: the saved PNG file
    /// stands for it, or a PNG made on a thread of its own (off the capture's path: this
    /// runs once the newer capture's notification is handed over). Kept whole if neither
    /// can be had.
    pub(crate) fn let_go(&mut self) {
        self.let_go_with(|source, stop| snip_output::encode::encode_png_fast(source, stop));
    }

    pub(crate) fn let_go_with(
        &mut self,
        encode: impl FnOnce(&Bitmap, &dyn Fn() -> bool) -> Option<Vec<u8>> + Send + 'static,
    ) {
        let Picture::Whole(whole) = &self.picture else {
            return;
        };
        let decode = |from| {
            Picture::Decode(Decode {
                capture: self.id,
                from,
            })
        };
        let clip_png = std::mem::take(&mut self.clip_png);
        if let Some(file) = self
            .saved
            .as_ref()
            .filter(|f| snip_output::format_of(f) == Some(snip_settings::ImageFormat::Png))
        {
            self.picture = decode(Source::File(file.clone()));
            return;
        }
        // The clipboard's PNG is the same encode: no second one.
        if let Some(png) = clip_png.get() {
            self.picture = decode(Source::Png(png));
            return;
        }
        let source = Arc::clone(whole);
        let result = Arc::new(OnceLock::new());
        let publish = Arc::clone(&result);
        let spawned = std::thread::Builder::new()
            .name("snip-kept-png".into())
            .spawn(move || {
                // A panic in the encoder keeps the picture whole; `catch_panic` tells Core's
                // crash handler that it is handled.
                // Every queued save and click owns a strong reference too. Once only the
                // publisher remains, there's no way to acquire another reader.
                let abandoned = || Arc::strong_count(&publish) == 1;
                let png = snip_win::catch_panic(AssertUnwindSafe(|| encode(&source, &abandoned)));
                // Drop the raw pixels before waking any waiting readers.
                let encoded = png.ok().flatten().ok_or(source);
                let _ = publish.set(encoded);
            });
        if spawned.is_ok() {
            self.picture = decode(Source::Encoding(result));
        }
    }

    /// Whether it still holds its whole picture (tests).
    #[cfg(test)]
    fn holds_whole(&self) -> bool {
        matches!(self.picture, Picture::Whole(_))
    }
}

/// The last [`KEPT`] captures that had a notification, oldest first.
#[derive(Default)]
pub(crate) struct KeptCaptures(VecDeque<Kept>);

impl KeptCaptures {
    /// Keeps `k`, in place of one with the same number (its file kept if `k` has none),
    /// and lets the older ones' whole pictures go ([`Kept::let_go`]); returns the number of
    /// the capture that had to go to make room.
    pub(crate) fn keep(&mut self, mut k: Kept) -> Option<u64> {
        if let Some(old) = self.take(k.id) {
            k.saved = k.saved.or(old.saved);
        }
        for older in &mut self.0 {
            older.let_go();
        }
        self.0.push_back(k);
        if self.0.len() > KEPT {
            self.0.pop_front().map(|e| e.id)
        } else {
            None
        }
    }

    pub(crate) fn get(&self, id: u64) -> Option<&Kept> {
        self.0.iter().find(|e| e.id == id)
    }

    pub(crate) fn get_mut(&mut self, id: u64) -> Option<&mut Kept> {
        self.0.iter_mut().find(|e| e.id == id)
    }

    /// A replacement or a returned error notice takes back its capture.
    pub(crate) fn take(&mut self, id: u64) -> Option<Kept> {
        let i = self.0.iter().position(|e| e.id == id)?;
        self.0.remove(i)
    }

    /// Compresses or switches every kept capture's raw bitmap to its saved PNG file while
    /// idle so a single 4K screenshot does not keep 33 MB of uncompressed BGRA in RAM.
    pub(crate) fn trim_idle(&mut self) {
        for entry in &mut self.0 {
            entry.let_go();
        }
    }
}

/// Shows the notifications. Swappable, so tests never show a real one.
pub trait Notifier {
    /// Whether notifications can be shown: false once Windows refused one, then the corner
    /// card shows instead.
    fn available(&self) -> bool;
    /// Shows the notification of `notice`, replacing one of the same capture. Returns at
    /// once; the work is done elsewhere.
    fn show(&mut self, notice: Notice);
    /// Removes the notification of `capture` from the screen and the notification centre.
    fn withdraw(&mut self, capture: u64);
    /// A capture's overlay is up, its picture frozen: the banners of snip's notifications
    /// still on screen leave it, so none covers the overlay (the picture keeps them); they
    /// stay in the notification centre. Returns at once.
    fn hide_banners(&mut self, _why: &'static str) {}
    /// What its notices pass on their way to Windows, for the window that hears of a lock
    /// first ([`Gate::heard`]).
    fn gate(&self) -> Option<Arc<Gate>> {
        None
    }
}

/// Hands back a notice that did not go to Windows: Windows
/// refused it (the notifier is unavailable from then on), or the session locked since the
/// notice was given, or may have. Core decides what becomes of it.
pub type RefusedSink = Box<dyn Fn(Notice) + Send>;

/// Makes the [`Notifier`] at Core's start, for the data folder and the run's session name;
/// a click on a notification calls the click sink, a refused notice the other. `None`:
/// this run shows the corner card only.
pub type NotifierFactory =
    Box<dyn FnOnce(&Path, &str, ClickSink, RefusedSink) -> Option<Box<dyn Notifier>>>;

/// No notifier: the corner card only (tests, copies with a data folder of their own).
pub(crate) fn no_notifier() -> NotifierFactory {
    Box::new(|_, _, _, _| None)
}

/// Windows' notifications, shown by a worker thread of their own.
pub(crate) fn windows_notifier() -> NotifierFactory {
    Box::new(|data_dir, session, on_click, on_refused| {
        WindowsNotifier::start(data_dir, session, on_click, on_refused)
            .map(|n| Box::new(n) as Box<dyn Notifier>)
    })
}

/// A withdrawal may reach Core while Windows is still busy with an earlier
/// banner. Only the worker or the withdrawal takes this picture, never both.
struct QueuedNotice {
    capture: u64,
    notice: Mutex<Option<Notice>>,
    withdrawn: AtomicBool,
    on_refused: Arc<dyn Fn(Notice) + Send + Sync>,
}

impl Drop for QueuedNotice {
    fn drop(&mut self) {
        // If startup fails the inbox drops its jobs, and a racing send can
        // fail too. Only notices neither taken nor withdrawn are left here.
        // An unsubmitted save failure already returns through its receipt.
        if let Some(n) = self.take()
            && n.receipt.is_none()
        {
            (self.on_refused)(n);
        }
    }
}

impl QueuedNotice {
    fn withdraw(&self) {
        self.withdrawn.store(true, Ordering::Release);
        drop(self.take());
    }

    fn withdrawn(&self) -> bool {
        self.withdrawn.load(Ordering::Acquire)
    }

    /// Even a notice already being built may lose its click target while
    /// Windows is quiet or while the worker is checking the session.
    fn pass(&self, gate: &Gate, locks: u64, lock_now: impl FnOnce() -> Option<bool>) -> Pass {
        let pass = gate.pass(locks, lock_now);
        if self.withdrawn() {
            Pass::Withdrawn
        } else {
            pass
        }
    }

    fn take(&self) -> Option<Notice> {
        self.notice
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

enum Job {
    /// With the gate's lock count as the notice was given ([`Gate::locks`]).
    Show(Arc<QueuedNotice>, u64),
    Withdraw(u64),
    /// The banners on screen leave it; the log's word for why.
    HideBanners(&'static str),
}

/// The worker that shows Windows' notifications: it registers the activator for clicks,
/// clears notifications an earlier run left (their captures are gone), and on exit clears
/// this run's and deletes their pictures.
struct WindowsNotifier {
    jobs: Option<Sender<Job>>,
    /// Do not keep a picture alive after the worker took it or stopped.
    waiting: Vec<Weak<QueuedNotice>>,
    ended: Receiver<()>,
    on_refused: Arc<dyn Fn(Notice) + Send + Sync>,
    available: Arc<AtomicBool>,
    gate: Arc<Gate>,
}

/// The last look before a notice goes to Windows, which shows notifications on the lock
/// screen: only a session known to be unlocked, and not locked since the notice was given,
/// lets it through. Nothing waits here.
#[derive(Default)]
pub struct Gate(Mutex<GateState>);

#[derive(Default)]
struct GateState {
    locked: bool,
    /// How many locks were heard of.
    locks: u64,
    /// Core ends: nothing more is shown.
    ending: bool,
}

/// What becomes of a notice at the [`Gate`].
#[derive(Debug, PartialEq, Eq)]
enum Pass {
    Go,
    /// Back to Core ([`RefusedSink`]).
    Back,
    Ended,
    Withdrawn,
}

impl Gate {
    fn state(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session locked or unlocked: Windows' message as it arrives, ahead of Core's own
    /// handling, or its answer to Core.
    pub(crate) fn heard(&self, locked: bool) {
        let mut s = self.state();
        s.locks += u64::from(locked && !s.locked);
        s.locked = locked;
    }

    /// Whether Windows' last word was a lock (tests).
    #[cfg(test)]
    pub(crate) fn is_shut(&self) -> bool {
        self.state().locked
    }

    fn locks(&self) -> u64 {
        self.state().locks
    }

    fn waiting_for_banner(&self, state: Option<i32>, elapsed: Duration) -> bool {
        state.is_some_and(|s| s != ACCEPTS_NOTIFICATIONS)
            && elapsed < QUIET_WAIT
            && !self.state().ending
    }

    fn end(&self) {
        self.state().ending = true;
    }

    /// Whether a notice given at the lock count `locks` may go. `lock_now` asks Windows, as
    /// the message of a lock may still be on its way, and a lock heard of meanwhile counts.
    fn pass(&self, locks: u64, lock_now: impl FnOnce() -> Option<bool>) -> Pass {
        let unlocked = lock_now() == Some(false);
        let s = self.state();
        if s.ending {
            Pass::Ended
        } else if unlocked && !s.locked && s.locks == locks {
            Pass::Go
        } else {
            Pass::Back
        }
    }
}

impl WindowsNotifier {
    fn start(
        data_dir: &Path,
        session: &str,
        on_click: ClickSink,
        on_refused: RefusedSink,
    ) -> Option<WindowsNotifier> {
        Self::start_with(data_dir, session, on_click, on_refused, Toasts::start)
    }

    fn start_with(
        data_dir: &Path,
        session: &str,
        on_click: ClickSink,
        on_refused: RefusedSink,
        start: impl FnOnce() -> Result<Toasts, snip_win::WinError> + Send + 'static,
    ) -> Option<WindowsNotifier> {
        let (jobs, inbox) = mpsc::channel();
        let (end_tx, ended) = mpsc::channel();
        let available = Arc::new(AtomicBool::new(true));
        let gate = Arc::new(Gate::default());
        // A send to a closed inbox returns on the caller. Serialize that
        // with returns from the worker and keep shutdown silent.
        let on_refused = {
            let gate = Arc::clone(&gate);
            let sink = Mutex::new(on_refused);
            Arc::new(move |n| {
                if !gate.state().ending {
                    sink.lock().unwrap_or_else(PoisonError::into_inner)(n);
                }
            })
        };
        let worker = Worker {
            gate: Arc::clone(&gate),
            data_dir: data_dir.to_path_buf(),
            session: session.to_owned(),
            available: Arc::clone(&available),
        };
        let spawned = std::thread::Builder::new()
            .name("snip-notify".into())
            .spawn(move || {
                worker.run(on_click, inbox, start);
                let _ = end_tx.send(());
            });
        match spawned {
            Ok(_) => Some(WindowsNotifier {
                jobs: Some(jobs),
                waiting: Vec::new(),
                ended,
                on_refused,
                available,
                gate,
            }),
            Err(e) => {
                warn!("notification: cannot start its thread ({e}); the corner card shows");
                None
            }
        }
    }

    fn send(&mut self, job: Job) {
        let sent = self.jobs.as_ref().is_some_and(|j| j.send(job).is_ok());
        if !sent {
            self.available.store(false, Ordering::Release);
        }
    }
}

impl Notifier for WindowsNotifier {
    fn available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    fn show(&mut self, notice: Notice) {
        let locks = self.gate.locks();
        self.waiting.retain(|n| n.strong_count() != 0);
        let queued = Arc::new(QueuedNotice {
            capture: notice.capture,
            notice: Mutex::new(Some(notice)),
            withdrawn: AtomicBool::new(false),
            on_refused: Arc::clone(&self.on_refused),
        });
        self.waiting.push(Arc::downgrade(&queued));
        self.send(Job::Show(queued, locks));
    }

    fn withdraw(&mut self, capture: u64) {
        self.waiting.retain(|weak| {
            let Some(queued) = weak.upgrade() else {
                return false;
            };
            if queued.capture == capture {
                queued.withdraw();
                return false;
            }
            true
        });
        self.send(Job::Withdraw(capture));
    }

    fn hide_banners(&mut self, why: &'static str) {
        self.send(Job::HideBanners(why));
    }

    fn gate(&self) -> Option<Arc<Gate>> {
        Some(Arc::clone(&self.gate))
    }
}

impl Drop for WindowsNotifier {
    fn drop(&mut self) {
        // The worker clears this run's notifications once its inbox closes; a Windows call
        // that hangs does not hold Core's exit past the wait.
        self.gate.end();
        self.jobs = None;
        let _ = self.ended.recv_timeout(EXIT_WAIT);
    }
}

struct Worker {
    gate: Arc<Gate>,
    data_dir: PathBuf,
    session: String,
    available: Arc<AtomicBool>,
}

impl Worker {
    fn run(
        &self,
        on_click: ClickSink,
        inbox: Receiver<Job>,
        start: impl FnOnce() -> Result<Toasts, snip_win::WinError>,
    ) {
        let started = Instant::now();
        let folder = self.data_dir.join(FOLDER);
        remove_pictures(&folder);
        let mut toasts = match start() {
            Ok(t) => t,
            Err(e) => {
                warn!("notification: unavailable ({e}); the corner card shows instead");
                self.available.store(false, Ordering::Release);
                return;
            }
        };
        if let Err(e) = toasts.register_activator(on_click) {
            warn!("notification: a click cannot reach Core ({e})");
        }
        // An earlier run's notifications would open nothing: their captures are gone.
        if let Err(e) = toasts.clear() {
            warn!("notification: cannot clear an earlier run's ({e})");
        }
        info!(ms = ms_since(started), "notification: ready");
        // Dropped before the notifier: COM objects of this thread.
        let mut banners = Banners::new();
        while let Ok(job) = inbox.recv() {
            match job {
                Job::Show(queued, locks) => {
                    // Still process explicit withdrawals and cleanup at exit.
                    if self.gate.state().ending {
                        continue;
                    }
                    let Some(notice) = queued.take() else {
                        continue;
                    };
                    let capture = notice.capture;
                    if let Some(shown) = self.show(&toasts, notice, locks, &queued) {
                        banners.shown(capture, Instant::now(), shown);
                    }
                }
                Job::HideBanners(why) => hide_banners(&toasts, &mut banners, why),
                Job::Withdraw(capture) => {
                    banners.forget(capture);
                    if let Err(e) = toasts.remove(&capture.to_string()) {
                        warn!(capture, "notification: cannot remove ({e})");
                    }
                    let _ =
                        std::fs::remove_file(picture_path(&self.data_dir, &self.session, capture));
                }
            }
        }
        drop(banners);
        if let Err(e) = toasts.clear() {
            warn!("notification: cannot clear at exit ({e})");
        }
        drop(toasts);
        remove_pictures(&folder);
    }

    /// Shows `n`'s notification; the notification shown, for its banner to be taken off
    /// the screen later ([`Banners`]).
    fn show(
        &self,
        toasts: &Toasts,
        mut n: Notice,
        locks: u64,
        queued: &QueuedNotice,
    ) -> Option<Shown> {
        let capture = n.capture;
        let started = Instant::now();
        let png = notice_png(&n);
        let path = picture_path(&self.data_dir, &self.session, n.capture);
        let written = !png.is_empty()
            && path
                .parent()
                .is_some_and(|dir| std::fs::create_dir_all(dir).is_ok())
            && match std::fs::write(&path, &png) {
                Ok(()) => true,
                Err(e) => {
                    warn!("notification: cannot write the picture ({e}); shown without it");
                    false
                }
            };
        let xml = notice_xml(&n, &self.session, written.then_some(path.as_path()));
        let built_ms = ms_since(started);
        // Wait (from the hand-over) until Windows would show a banner, at most QUIET_WAIT.
        let state_first = user_notification_state();
        let mut state = state_first;
        while self.gate.waiting_for_banner(state, started.elapsed()) && !queued.withdrawn() {
            std::thread::sleep(QUIET_POLL);
            state = user_notification_state();
        }
        if queued.withdrawn() || self.gate.state().ending {
            // The matching Withdraw job or exit cleanup removes this picture file.
            return None;
        }
        let waited_ms = ms_since(started) - built_ms;
        let mut pass = Pass::Go;
        let last = || {
            pass = queued.pass(&self.gate, locks, snip_win::session_lock);
            pass == Pass::Go
        };
        let shown = Instant::now();
        let ended = n.receipt.as_ref().and_then(|r| r.0.clone());
        match toasts.show_kept(&xml, &n.capture.to_string(), last, ended) {
            Ok(None) => {
                info!(capture, ?pass, "notification: not shown");
                let _ = std::fs::remove_file(&path);
                if pass == Pass::Back {
                    (queued.on_refused)(n);
                }
                None
            }
            Ok(Some(kept)) => {
                if let Some(receipt) = &mut n.receipt {
                    receipt.submitted();
                }
                info!(
                    capture = n.capture,
                    built_ms,
                    state_first,
                    state,
                    waited_ms,
                    show_ms = ms_since(shown),
                    // From the picture on the clipboard to Windows having taken the notification.
                    after_clipboard_ms = n.copied_at.map(ms_since),
                    bytes = png.len(),
                    "notification: shown"
                );
                Some(kept)
            }
            Err(e) => {
                warn!(
                    capture,
                    "notification: Windows refused it ({e}); the corner card shows from now on"
                );
                self.available.store(false, Ordering::Release);
                (queued.on_refused)(n);
                None
            }
        }
    }
}

/// Takes the banners of snip's notifications still on screen off it ([`Banners`]), so none
/// covers a capture's overlay; each stays in the notification centre. Logs what it did, and
/// how many the centre holds after, which shows that the entries stayed.
fn hide_banners(toasts: &Toasts, banners: &mut Banners<Shown>, why: &'static str) {
    let started = Instant::now();
    let seconds = snip_win::notification::banner_seconds()
        .filter(|s| *s > 0)
        .unwrap_or(BANNER_SECONDS);
    let stays = Duration::from_secs(u64::from(seconds)) + BANNER_MARGIN;
    let taken = banners.take_on_screen(started, stays);
    if taken.is_empty() {
        return;
    }
    let of = taken.len();
    let mut hidden = 0;
    for (capture, at, shown) in taken {
        match toasts.hide(&shown) {
            Ok(()) => hidden += 1,
            Err(e) => {
                warn!(capture, why, "notification: banner not hidden ({e})");
                // Tried again by the next capture's call; its time on screen still counts.
                banners.shown(capture, at, shown);
            }
        }
    }
    info!(
        why,
        hidden,
        of,
        banner_s = seconds,
        hide_ms = ms_since(started),
        in_centre = toasts.in_centre().ok(),
        "notification: banners taken off the screen for a capture"
    );
}

/// The notification's picture as the PNG file Windows reads: fdeflate's fast compression
/// (the clipboard's encoder), several times quicker than the file encoder's for the same
/// pixels in a file about a quarter larger, which only Windows reads, once, from the data
/// folder. Empty if the encoder fails.
fn hero_png(hero: &Bitmap) -> Vec<u8> {
    snip_output::encode::encode_png_fast(hero, || false).unwrap_or_default()
}

/// Cached blurred shadow alpha bytes for one fitted picture size `(pw, ph)`, covering only
/// the non-zero row band `[row_lo..row_hi)` of [`HERO`]. At most `728 * 364` bytes (~259 KiB),
/// reused across repeated captures of the same aspect ratio (every full-screen shot).
struct CachedShadow {
    size: Size,
    row_lo: usize,
    row_hi: usize,
    alpha: Vec<u8>,
}

thread_local! {
    static HERO_SHADOW: RefCell<Option<CachedShadow>> = const { RefCell::new(None) };
}

/// Computes the rounded-rect shadow alpha bytes for a `pic_size` (`pw` x `ph`) thumbnail
/// placed at `(x0, y0)` inside [`HERO`].
fn build_shadow_alpha(pic_size: Size, x0: u32, y0: u32) -> CachedShadow {
    let (pw, ph) = (pic_size.w, pic_size.h);
    let (w, h) = (HERO.w as usize, HERO.h as usize);
    let mut shadow = vec![0f32; w * h];
    let corner = (hero_radius(pw, ph).ceil() as u32).min(pw).min(ph);
    let right = corner.max(pw - corner);
    let mut row_lo = h;
    let mut row_hi = 0usize;
    for y in 0..ph {
        let sy = (y0 + y + SHADOW_DROP) as usize;
        if sy >= h {
            break;
        }
        row_lo = row_lo.min(sy);
        row_hi = row_hi.max(sy + 1);
        let row = &mut shadow[sy * w + x0 as usize..][..pw as usize];
        if y >= corner && y < ph - corner {
            row.fill(1.0);
        } else {
            row[corner as usize..right as usize].fill(1.0);
            for x in (0..corner).chain(right..pw) {
                row[x as usize] = corner_coverage(x, y, pw, ph);
            }
        }
    }
    if row_lo >= row_hi {
        return CachedShadow {
            size: pic_size,
            row_lo: 0,
            row_hi: 0,
            alpha: Vec::new(),
        };
    }
    let mut tmp = vec![0f32; w * h];
    let mut col_sum = vec![0f32; w];
    for _ in 0..3 {
        (row_lo, row_hi) = box_blur_active(&mut shadow, &mut tmp, &mut col_sum, row_lo, row_hi);
    }
    let alpha = shadow[row_lo * w..row_hi * w]
        .iter()
        .map(|&a| round_to_u8(a * SHADOW_ALPHA))
        .collect();
    CachedShadow {
        size: pic_size,
        row_lo,
        row_hi,
        alpha,
    }
}

/// Blends `pic_row` over `out_row` with full corner coverage (`c == 1.0`), fast-pathing
/// opaque pixels.
#[inline]
fn composite_full_coverage(out_row: &mut [u8], pic_row: &[u8]) {
    for (d, s) in out_row
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(pic_row.as_chunks::<4>().0)
    {
        if s[3] == 255 {
            *d = *s;
            continue;
        }
        let keep = 1.0 - f32::from(s[3]) / 255.0;
        for (d, &s) in d.iter_mut().zip(s) {
            *d = round_to_u8(f32::from(s) + f32::from(*d) * keep);
        }
    }
}

/// Blends one pixel at `(x, y)` with rounded-corner `coverage`.
#[inline]
fn composite_corner_pixel(d: &mut [u8; 4], s: &[u8; 4], c: f32) {
    if c <= 0.0 {
        return;
    }
    if c == 1.0 && s[3] == 255 {
        *d = *s;
        return;
    }
    let src_a = f32::from(s[3]) / 255.0 * c;
    let keep = 1.0 - src_a;
    for (d, &s) in d.iter_mut().zip(s) {
        *d = round_to_u8(f32::from(s) * c + f32::from(*d) * keep);
    }
}

const HERO_FIT: Size = Size {
    w: HERO.w - 2 * HERO_SIDE,
    h: HERO.h - HERO_TOP - HERO_BOTTOM,
};

fn hero_thumbnail(capture: &Bitmap) -> Cow<'_, Bitmap> {
    let Size { w, h } = capture.size;
    if (1..=HERO_FIT.w).contains(&w) && (1..=HERO_FIT.h).contains(&h) {
        Cow::Borrowed(capture)
    } else {
        Cow::Owned(thumbnail(capture, HERO_FIT))
    }
}

/// The notification's picture: `capture` fitted into [`HERO`] inside its margins, never
/// enlarged, centred across and in the space between the top and bottom margins, its corners
/// rounded, over a soft shadow, on transparency. Premultiplied BGRA, as [`Bitmap`]. Pure.
pub(crate) fn hero_picture(capture: &Bitmap) -> Bitmap {
    let pic = hero_thumbnail(capture);
    let (pw, ph) = (pic.size.w, pic.size.h);
    let (x0, y0) = ((HERO.w - pw) / 2, HERO_TOP + (HERO_FIT.h - ph) / 2);
    let w = HERO.w as usize;
    let mut out = Bitmap::new(HERO);
    HERO_SHADOW.with(|slot| {
        let mut guard = slot.borrow_mut();
        let cached = match guard.as_ref() {
            Some(c) if c.size == pic.size => c,
            _ => guard.insert(build_shadow_alpha(pic.size, x0, y0)),
        };
        if cached.row_lo < cached.row_hi {
            let dst = &mut out.bgra[cached.row_lo * w * 4..cached.row_hi * w * 4];
            for (px, &a) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&cached.alpha) {
                px[3] = a;
            }
        }
    });
    // The capture over it, premultiplied "over", its corners rounded. Only the four corner
    // squares of radius `hero_radius(pw, ph)` have coverage below 1.0.
    let corner = (hero_radius(pw, ph).ceil() as u32).min(pw).min(ph);
    let right = corner.max(pw - corner);
    let pic_rows = pic.bgra.chunks_exact(pw as usize * 4);
    for (y, pic_row) in (0..ph).zip(pic_rows) {
        let d0 = ((y0 + y) as usize * w + x0 as usize) * 4;
        let out_row = &mut out.bgra[d0..d0 + pw as usize * 4];
        if y >= corner && y < ph - corner {
            composite_full_coverage(out_row, pic_row);
        } else {
            let middle = corner as usize * 4..right as usize * 4;
            composite_full_coverage(&mut out_row[middle.clone()], &pic_row[middle]);
            let dst = out_row.as_chunks_mut::<4>().0;
            let src = pic_row.as_chunks::<4>().0;
            for x in (0..corner).chain(right..pw) {
                composite_corner_pixel(
                    &mut dst[x as usize],
                    &src[x as usize],
                    corner_coverage(x, y, pw, ph),
                );
            }
        }
    }
    out
}

/// `x.round().clamp(0.0, 255.0) as u8`, without the call to the C library's `roundf` that
/// `f32::round` compiles to on processors without SSE4.1 (the build's baseline): the same
/// byte for every `x` that is not NaN. Halves round away from zero, as `round` does.
fn round_to_u8(x: f32) -> u8 {
    // Negative values, -0.0 and NaN: `round` gives at most -0.0, which clamps to 0.
    if x.is_nan() || x <= 0.0 {
        return 0;
    }
    if x >= 255.0 {
        return 255;
    }
    // Exact: both are below 2^23, where an f32 holds every integer and every difference.
    let whole = x as u32;
    let up = x - whole as f32 >= 0.5;
    (whole + u32::from(up)) as u8
}

fn hero_radius(w: u32, h: u32) -> f32 {
    HERO_RADIUS.min(w as f32 / 2.0).min(h as f32 / 2.0)
}

/// The play badge on a recording's picture: the 2026-12-12 board's 40 DIP disc on its
/// 170 DIP frame, twice over as [`HERO`] is (364 DIPs wide at 200 %). Its disc's radius, in
/// pixels.
const BADGE_RADIUS: f32 = 40.0;
/// How dark the disc is (0-1): it shows the badge on a light frame.
const BADGE_DISC_ALPHA: f32 = 0.55;
/// The light rim around the disc, its width in pixels and strength (0-1): it shows the
/// badge on a dark frame.
const BADGE_RIM: f32 = 2.0;
const BADGE_RIM_ALPHA: f32 = 0.35;
/// The badge's soft shadow: its drop and spread (a Gaussian's sigma), in pixels, and its
/// strength (0-1).
const BADGE_SHADOW_DROP: f32 = 4.0;
const BADGE_SHADOW_SIGMA: f32 = 8.0;
const BADGE_SHADOW_ALPHA: f32 = 0.4;
/// The white triangle, from the badge's middle in pixels: its upright side's `x`, its
/// tip's `x`, and its half height (its own middle a little right of the disc's, as a play
/// mark's is).
const BADGE_TRIANGLE: (f32, f32, f32) = (-10.0, 16.0, 16.0);
/// The square the badge is drawn in, in pixels: the disc, its rim and its shadow.
const BADGE_SIDE: u32 = 136;
/// Where the badge's middle sits in [`HERO`]: the middle of the frame, which
/// [`hero_picture`] centres across and between its top and bottom margins.
const BADGE_CENTRE: (f32, f32) = (
    (HERO.w / 2) as f32,
    (HERO_TOP + (HERO.h - HERO_TOP - HERO_BOTTOM) / 2) as f32,
);

/// Draws the play badge into `hero` (a [`hero_picture`]), a recording's picture: a dark
/// disc with a light rim and a soft shadow, a white triangle. Blends only the badge's
/// square with a premultiplied, anti-aliased mask made once; nothing allocated after the
/// first call.
fn draw_play_badge(hero: &mut Bitmap) {
    static MASK: OnceLock<Vec<u8>> = OnceLock::new();
    let mask = MASK.get_or_init(badge_mask);
    let side = BADGE_SIDE as usize;
    let x0 = BADGE_CENTRE.0 as usize - side / 2;
    let y0 = BADGE_CENTRE.1 as usize - side / 2;
    let w = HERO.w as usize;
    for (row, m) in mask.chunks_exact(side * 4).enumerate() {
        let start = ((y0 + row) * w + x0) * 4;
        let dst = &mut hero.bgra[start..start + side * 4];
        for (d, m) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(m.as_chunks::<4>().0)
        {
            let keep = 255 - u16::from(m[3]);
            if keep == 255 {
                continue;
            }
            // Premultiplied "over": the mask's channels never exceed its alpha, so the sum
            // stays within 255.
            for (d, m) in d.iter_mut().zip(m) {
                *d = (u16::from(*m) + (u16::from(*d) * keep + 127) / 255) as u8;
            }
        }
    }
}

/// The badge's mask, [`BADGE_SIDE`] square, premultiplied BGRA (grey: white over black
/// with some alpha), its middle at the square's middle. Layered bottom to top: the shadow
/// and the rim outside the disc, the disc, the triangle (4 x 4 samples a pixel).
fn badge_mask() -> Vec<u8> {
    let side = BADGE_SIDE as usize;
    let half = BADGE_SIDE as f32 / 2.0;
    let (left, tip, half_h) = BADGE_TRIANGLE;
    let inside_triangle =
        |x: f32, y: f32| x >= left && y.abs() <= half_h * (tip - x) / (tip - left);
    // Premultiplied grey `v` and alpha `a`, with `cv` at `ca` painted over them.
    let over =
        |(v, a): (f32, f32), cv: f32, ca: f32| (cv * ca + v * (1.0 - ca), ca + a * (1.0 - ca));
    let mut out = vec![0u8; side * side * 4];
    for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (col, row) = ((i % side) as f32, (i / side) as f32);
        let (x, y) = (col + 0.5 - half, row + 0.5 - half);
        let d = x.hypot(y);
        let disc = (BADGE_RADIUS - d + 0.5).clamp(0.0, 1.0);
        let rim = (BADGE_RADIUS + BADGE_RIM - d + 0.5).clamp(0.0, 1.0) - disc;
        let dropped = x.hypot(y - BADGE_SHADOW_DROP);
        let shadow = BADGE_SHADOW_ALPHA
            * snip_render::normal_above((dropped - BADGE_RADIUS) / BADGE_SHADOW_SIGMA)
            * (1.0 - disc);
        let mut va = (0.0, shadow);
        va = over(va, 1.0, BADGE_RIM_ALPHA * rim);
        va = over(va, 0.0, BADGE_DISC_ALPHA * disc);
        if x >= left - 1.0 && x <= tip + 1.0 && y.abs() <= half_h + 1.0 {
            let hits = (0u8..16)
                .filter(|&s| {
                    let sx = col + (f32::from(s % 4) + 0.5) / 4.0 - half;
                    let sy = row + (f32::from(s / 4) + 0.5) / 4.0 - half;
                    inside_triangle(sx, sy)
                })
                .count();
            va = over(va, 1.0, hits as f32 / 16.0);
        }
        let v = (va.0 * 255.0).round().clamp(0.0, 255.0) as u8;
        let a = (va.1 * 255.0).round().clamp(0.0, 255.0) as u8;
        *px = [v, v, v, a];
    }
    out
}

/// How much of pixel (`x`, `y`) lies inside a `w` x `h` rectangle with [`HERO_RADIUS`]
/// corners, 0 to 1 (a half-pixel soft edge on the curves).
fn corner_coverage(x: u32, y: u32, w: u32, h: u32) -> f32 {
    let r = hero_radius(w, h);
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let cx = px.clamp(r, w as f32 - r);
    let cy = py.clamp(r, h as f32 - r);
    let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
    (r - dist + 0.5).clamp(0.0, 1.0)
}

/// One box blur pass of radius `r` over the non-zero row band `[row_lo..row_hi)` of `a`
/// (`w` x `h`), returning the expanded non-zero row band `(out_lo, out_hi)`.
///
/// Skips empty rows outside the active band, copies consecutive bit-identical interior rows
/// in the horizontal pass without re-blurring, and fuses the vertical sliding-window update
/// and multiply into one pass per row (preserving the exact IEEE-754 operation order of
/// [`box_blur`]).
fn box_blur_active(
    a: &mut [f32],
    tmp: &mut [f32],
    col_sum: &mut [f32],
    row_lo: usize,
    row_hi: usize,
) -> (usize, usize) {
    let (w, h, r) = (HERO.w as usize, HERO.h as usize, SHADOW_BLUR);
    let inv_n = 1.0 / (2 * r + 1) as f32;
    for y in row_lo..row_hi {
        let row = &a[y * w..(y + 1) * w];
        if y > row_lo && row == &a[(y - 1) * w..y * w] {
            let (prev_part, cur_part) = tmp.split_at_mut(y * w);
            cur_part[..w].copy_from_slice(&prev_part[(y - 1) * w..]);
            continue;
        }
        let dst = &mut tmp[y * w..(y + 1) * w];
        let mut sum: f32 = row[..=r].iter().sum();
        dst[0] = sum * inv_n;
        for x in 1..=r {
            sum += row[x + r];
            dst[x] = sum * inv_n;
        }
        for x in (r + 1)..(w - r) {
            sum += row[x + r] - row[x - r - 1];
            dst[x] = sum * inv_n;
        }
        for x in (w - r)..w {
            sum -= row[x - r - 1];
            dst[x] = sum * inv_n;
        }
    }
    let out_lo = row_lo.saturating_sub(r);
    let out_hi = (row_hi + r).min(h);
    let cols = &mut col_sum[..w];
    cols.fill(0.0);
    let init_lo = row_lo.max(out_lo.saturating_sub(r));
    let init_hi = (out_lo + r + 1).min(row_hi);
    for yy in init_lo..init_hi {
        let row = &tmp[yy * w..(yy + 1) * w];
        for (s, &v) in cols.iter_mut().zip(row) {
            *s += v;
        }
    }
    for (d, &s) in a[out_lo * w..(out_lo + 1) * w].iter_mut().zip(cols.iter()) {
        *d = s * inv_n;
    }
    for y in (out_lo + 1)..out_hi {
        let has_add = y + r < row_hi;
        let has_sub = y > r && (y - r - 1) >= row_lo;
        let dst = &mut a[y * w..(y + 1) * w];
        match (has_add, has_sub) {
            (true, true) => {
                let add_row = &tmp[(y + r) * w..(y + r + 1) * w];
                let sub_row = &tmp[(y - r - 1) * w..(y - r) * w];
                for (((s, &add), &sub), d) in cols.iter_mut().zip(add_row).zip(sub_row).zip(dst) {
                    *s += add;
                    *s -= sub;
                    *d = *s * inv_n;
                }
            }
            (true, false) => {
                let add_row = &tmp[(y + r) * w..(y + r + 1) * w];
                for ((s, &add), d) in cols.iter_mut().zip(add_row).zip(dst) {
                    *s += add;
                    *d = *s * inv_n;
                }
            }
            (false, true) => {
                let sub_row = &tmp[(y - r - 1) * w..(y - r) * w];
                for ((s, &sub), d) in cols.iter_mut().zip(sub_row).zip(dst) {
                    *s -= sub;
                    *d = *s * inv_n;
                }
            }
            (false, false) => {
                for (d, &s) in dst.iter_mut().zip(cols.iter()) {
                    *d = s * inv_n;
                }
            }
        }
    }
    (out_lo, out_hi)
}

/// Deletes the pictures in snip's own notification folder (the folder stays).
fn remove_pictures(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("png"))
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Run the production queue with the worker stopped before its first receive.
#[cfg(test)]
pub(crate) fn held_queue() -> (Box<dyn Notifier>, impl Fn() -> Vec<Notice>) {
    let (queue, inbox) = tests::queued_notifier();
    (Box::new(queue), move || {
        inbox
            .try_iter()
            .filter_map(|job| match job {
                Job::Show(q, _) => q.take(),
                _ => None,
            })
            .collect()
    })
}

#[cfg(test)]
mod tests;
