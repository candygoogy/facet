//! The Windows notification after a capture: what
//! it says, the captures a click can still open, and the worker that shows it.
//!
//! Nothing here runs on the capture's path: the UI thread only hands a [`Notice`] to the
//! worker (a channel send), after the picture is on the clipboard and the overlay no longer
//! needs the thread. The worker makes the small picture, writes it, builds the XML and asks
//! Windows to show it.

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
    MARKUP_AND_SHARE, PICTURE_DESCRIPTION, PreviewNote, SAVE_ELSEWHERE, preview_lines, thumbnail,
};
use snip_win::notification::{
    ACCEPTS_NOTIFICATIONS, ClickSink, Shown, ToastText, Toasts, toast_xml, user_notification_state,
};
use tracing::{debug, info, warn};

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
/// (more, for the shadow's drop). Tuned smaller: the capture is about
/// 6 % bigger than with 22 all round.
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
                let badge = Instant::now();
                draw_play_badge(&mut hero);
                debug!(
                    us = badge.elapsed().as_micros() as u64,
                    "notification: play badge drawn"
                );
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
    /// ([`snip_output::copy_image_then`]).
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

    /// Whether it holds exactly the PNG `png` (tests).
    #[cfg(test)]
    fn holds_png(&self, png: &Arc<Vec<u8>>) -> bool {
        matches!(&self.picture, Picture::Decode(Decode { from: Source::Png(p), .. }) if Arc::ptr_eq(p, png))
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
pub fn no_notifier() -> NotifierFactory {
    Box::new(|_, _, _, _| None)
}

/// Windows' notifications, shown by a worker thread of their own.
pub fn windows_notifier() -> NotifierFactory {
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
    /// Logs how many of snip's notifications the notification centre holds (tests).
    #[cfg(test)]
    CountInCentre(Sender<Option<u32>>),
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
    pub fn heard(&self, locked: bool) {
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
                #[cfg(test)]
                Job::CountInCentre(reply) => {
                    let _ = reply.send(toasts.in_centre().ok());
                }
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
fn build_shadow_alpha(pic_size: Size, x0: u32, y0: u32, coverage: &Coverage) -> CachedShadow {
    let (pw, ph) = (pic_size.w, pic_size.h);
    let (w, h) = (HERO.w as usize, HERO.h as usize);
    let mut shadow = vec![0f32; w * h];
    let corner = (coverage.r.ceil() as u32).min(pw).min(ph);
    let mid_y_start = corner;
    let mid_y_end = ph.saturating_sub(corner);
    let mid_x_start = corner;
    let mid_x_end = pw.saturating_sub(corner);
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
        if y >= mid_y_start && y < mid_y_end {
            row.fill(1.0);
        } else if mid_x_start < mid_x_end {
            for x in 0..mid_x_start {
                row[x as usize] = coverage.at(x, y);
            }
            row[mid_x_start as usize..mid_x_end as usize].fill(1.0);
            for x in mid_x_end..pw {
                row[x as usize] = coverage.at(x, y);
            }
        } else {
            for (x, s) in (0..pw).zip(row) {
                *s = coverage.at(x, y);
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
        (row_lo, row_hi) = box_blur_active(
            &mut shadow,
            &mut tmp,
            &mut col_sum,
            w,
            h,
            SHADOW_BLUR,
            row_lo,
            row_hi,
        );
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
    let coverage = Coverage::new(pw, ph);
    let mut out = Bitmap::new(HERO);
    // The shadow's coverage depends only on `(pw, ph)`: reuse the blurred alpha mask across
    // repeated captures of the same aspect ratio (every full-screen shot).
    HERO_SHADOW.with(|slot| {
        let mut guard = slot.borrow_mut();
        let cached = match guard.as_ref() {
            Some(c) if c.size == pic.size => c,
            _ => guard.insert(build_shadow_alpha(pic.size, x0, y0, &coverage)),
        };
        if cached.row_lo < cached.row_hi {
            let dst = &mut out.bgra[cached.row_lo * w * 4..cached.row_hi * w * 4];
            for (px, &a) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&cached.alpha) {
                px[3] = a;
            }
        }
    });
    // The capture over it, premultiplied "over", its corners rounded. Only the four corner
    // squares of radius `coverage.r` have coverage below 1.0.
    let corner = (coverage.r.ceil() as u32).min(pw).min(ph);
    let mid_y_start = corner;
    let mid_y_end = ph.saturating_sub(corner);
    let mid_x_start = corner;
    let mid_x_end = pw.saturating_sub(corner);
    let pic_rows = pic.bgra.chunks_exact(pw as usize * 4);
    for (y, pic_row) in (0..ph).zip(pic_rows) {
        let d0 = ((y0 + y) as usize * w + x0 as usize) * 4;
        let out_row = &mut out.bgra[d0..d0 + pw as usize * 4];
        if y >= mid_y_start && y < mid_y_end {
            composite_full_coverage(out_row, pic_row);
        } else if mid_x_start < mid_x_end {
            let lx = mid_x_start as usize * 4;
            let rx = mid_x_end as usize * 4;
            for (x, (d, s)) in (0..mid_x_start).zip(
                out_row[..lx]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(pic_row[..lx].as_chunks::<4>().0),
            ) {
                composite_corner_pixel(d, s, coverage.at(x, y));
            }
            composite_full_coverage(&mut out_row[lx..rx], &pic_row[lx..rx]);
            for (x, (d, s)) in (mid_x_end..pw).zip(
                out_row[rx..]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(pic_row[rx..].as_chunks::<4>().0),
            ) {
                composite_corner_pixel(d, s, coverage.at(x, y));
            }
        } else {
            for (x, (d, s)) in (0..pw).zip(
                out_row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(pic_row.as_chunks::<4>().0),
            ) {
                composite_corner_pixel(d, s, coverage.at(x, y));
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

/// [`corner_coverage`] for one `w` x `h` rectangle, with the inside (where the rounded
/// corners do not reach) answered without the distance's square root: the same value, 1.0,
/// that `corner_coverage` gives there.
struct Coverage {
    w: u32,
    h: u32,
    r: f32,
}

impl Coverage {
    fn new(w: u32, h: u32) -> Coverage {
        Coverage {
            w,
            h,
            r: HERO_RADIUS.min(w as f32 / 2.0).min(h as f32 / 2.0),
        }
    }

    fn at(&self, x: u32, y: u32) -> f32 {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        let r = self.r;
        // `corner_coverage` clamps the point to the inner rectangle; a point already in
        // it is at distance 0, and `r + 0.5` (r >= 0.5) clamps to 1.0.
        if px >= r && px <= self.w as f32 - r && py >= r && py <= self.h as f32 - r {
            return 1.0;
        }
        corner_coverage(x, y, self.w, self.h)
    }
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
pub(crate) fn draw_play_badge(hero: &mut Bitmap) {
    static MASK: OnceLock<Vec<u8>> = OnceLock::new();
    if hero.size != HERO {
        return;
    }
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
            * normal_cdf((BADGE_RADIUS - dropped) / BADGE_SHADOW_SIGMA)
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

/// The standard normal distribution's cumulative function (Abramowitz and Stegun 7.1.26
/// for erf, within 1.5e-7): how much of a Gaussian-blurred edge lies `x` sigmas inside.
fn normal_cdf(x: f32) -> f32 {
    let z = x.abs() / std::f32::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152 + t * 1.061_405_4))));
    let erf = 1.0 - poly * (-z * z).exp();
    if x >= 0.0 {
        0.5 * (1.0 + erf)
    } else {
        0.5 * (1.0 - erf)
    }
}

/// How much of pixel (`x`, `y`) lies inside a `w` x `h` rectangle with [`HERO_RADIUS`]
/// corners, 0 to 1 (a half-pixel soft edge on the curves).
fn corner_coverage(x: u32, y: u32, w: u32, h: u32) -> f32 {
    let r = HERO_RADIUS.min(w as f32 / 2.0).min(h as f32 / 2.0);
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
#[allow(clippy::too_many_arguments)]
fn box_blur_active(
    a: &mut [f32],
    tmp: &mut [f32],
    col_sum: &mut [f32],
    w: usize,
    h: usize,
    r: usize,
    row_lo: usize,
    row_hi: usize,
) -> (usize, usize) {
    if w == 0 || h == 0 || row_lo >= row_hi {
        return (row_lo, row_hi);
    }
    let inv_n = 1.0 / (2 * r + 1) as f32;
    for y in row_lo..row_hi {
        let row = &a[y * w..(y + 1) * w];
        if y > row_lo && row == &a[(y - 1) * w..y * w] {
            let (prev_part, cur_part) = tmp.split_at_mut(y * w);
            cur_part[..w].copy_from_slice(&prev_part[(y - 1) * w..]);
            continue;
        }
        let dst = &mut tmp[y * w..(y + 1) * w];
        let mut sum: f32 = row[..=r.min(w - 1)].iter().sum();
        dst[0] = sum * inv_n;
        if w > 2 * r + 1 {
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
        } else {
            for x in 1..w {
                if let Some(&add) = row.get(x + r) {
                    sum += add;
                }
                if x > r {
                    sum -= row[x - r - 1];
                }
                dst[x] = sum * inv_n;
            }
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

/// One box blur pass of radius `r` over `a` (`w` x `h`), across then down, in `O(w * h)`
/// using a sliding window sum and caller-supplied scratch buffers `tmp` (`w * h`) and
/// `col_sum` (`w`). Kept for the reference test.
#[cfg(test)]
fn box_blur(a: &mut [f32], tmp: &mut [f32], col_sum: &mut [f32], w: usize, h: usize, r: usize) {
    if w == 0 || h == 0 {
        return;
    }
    let inv_n = 1.0 / (2 * r + 1) as f32;
    for y in 0..h {
        let row = &a[y * w..(y + 1) * w];
        let dst = &mut tmp[y * w..(y + 1) * w];
        let mut sum: f32 = row[..=r.min(w - 1)].iter().sum();
        dst[0] = sum * inv_n;
        if w > 2 * r + 1 {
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
        } else {
            for x in 1..w {
                if let Some(&add) = row.get(x + r) {
                    sum += add;
                }
                if x > r {
                    sum -= row[x - r - 1];
                }
                dst[x] = sum * inv_n;
            }
        }
    }
    let cols = &mut col_sum[..w];
    cols.fill(0.0);
    for yy in 0..=r.min(h - 1) {
        let row = &tmp[yy * w..(yy + 1) * w];
        for (s, &v) in cols.iter_mut().zip(row) {
            *s += v;
        }
    }
    for (d, &s) in a[..w].iter_mut().zip(cols.iter()) {
        *d = s * inv_n;
    }
    for y in 1..h {
        if y + r < h {
            let add_row = &tmp[(y + r) * w..(y + r + 1) * w];
            for (s, &v) in cols.iter_mut().zip(add_row) {
                *s += v;
            }
        }
        if y > r {
            let sub_row = &tmp[(y - r - 1) * w..(y - r) * w];
            for (s, &v) in cols.iter_mut().zip(sub_row) {
                *s -= v;
            }
        }
        let dst = &mut a[y * w..(y + 1) * w];
        for (d, &s) in dst.iter_mut().zip(cols.iter()) {
            *d = s * inv_n;
        }
    }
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

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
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
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    use snip_win::SaveFailure;

    #[test]
    fn a_quiet_desktop_does_not_hold_up_notification_shutdown() {
        let gate = Gate::default();
        let quiet = Some(ACCEPTS_NOTIFICATIONS + 1);
        assert!(gate.waiting_for_banner(quiet, Duration::ZERO));
        assert!(!gate.waiting_for_banner(None, Duration::ZERO));
        assert!(!gate.waiting_for_banner(Some(ACCEPTS_NOTIFICATIONS), Duration::ZERO));
        assert!(!gate.waiting_for_banner(quiet, QUIET_WAIT));
        gate.end();
        assert!(!gate.waiting_for_banner(quiet, QUIET_POLL));
    }

    /// Only a session known to be unlocked lets a notice through, and no lock since the
    /// notice was given, not even one heard of while Windows is asked.
    #[test]
    fn a_notice_passes_only_while_the_session_is_known_to_be_unlocked() {
        let gate = Gate::default();
        assert_eq!(gate.pass(0, || Some(false)), Pass::Go);
        assert_eq!(gate.pass(0, || Some(true)), Pass::Back);
        assert_eq!(gate.pass(0, || None), Pass::Back);
        let locks = |unlocks: bool| {
            gate.heard(true);
            if unlocks {
                gate.heard(false);
            }
            Some(false)
        };
        assert_eq!(gate.pass(0, || locks(false)), Pass::Back);
        assert_eq!(gate.pass(1, || Some(false)), Pass::Back, "still locked");
        gate.heard(false);
        assert_eq!(gate.pass(1, || Some(false)), Pass::Go);
        assert_eq!(gate.pass(1, || locks(true)), Pass::Back);
        gate.end();
        assert_eq!(gate.pass(2, || Some(false)), Pass::Ended);
    }

    /// A failure's notification has no picture, whatever its capture holds.
    #[test]
    fn a_failure_s_notification_has_no_picture() {
        let has = |note| {
            !notice_png(&Notice {
                receipt: None,
                capture: 1,
                note,
                auto_save: true,
                picture: Arc::new(Bitmap::new(Size { w: 4, h: 4 })),
                copied_at: None,
                clip: None,
            })
            .is_empty()
        };
        assert!(has(PreviewNote::None));
        assert!(!has(PreviewNote::CopyFailed));
        assert!(!has(PreviewNote::SaveFailed {
            reason: "full".to_owned(),
            kind: SaveFailure::DiskFull,
        }));
    }

    /// A clip's notice shows its picture, unless it says that something went wrong.
    #[test]
    fn a_clip_s_failure_notification_has_no_picture() {
        let dir = std::env::current_exe()
            .expect("test program path")
            .with_file_name("snip-core-clip-picture");
        std::fs::create_dir_all(&dir).expect("scratch folder");
        let thumbnail = dir.join("clip.png");
        let png = snip_output::encode_png(&Bitmap::new(Size { w: 64, h: 36 }));
        std::fs::write(&thumbnail, png).expect("the picture");
        let has = |warning| {
            !notice_png(&Notice {
                receipt: None,
                capture: 1,
                note: PreviewNote::None,
                auto_save: false,
                picture: Arc::new(Bitmap::new(Size { w: 1, h: 1 })),
                copied_at: None,
                clip: Some(ClipNotice::Saved {
                    path: dir.join("clip.mp4"),
                    thumbnail: Some(thumbnail.clone()),
                    warning,
                }),
            })
            .is_empty()
        };
        assert!(has(None));
        assert!(!has(Some(snip_render::ClipWarning::new(
            crate::record_flow::COPY_FAILED_TITLE,
            crate::record_flow::COPY_FAILED,
        ))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_capture_takes_off_only_banners_still_on_screen_and_each_once() {
        let t0 = Instant::now();
        let stays = Duration::from_secs(5) + BANNER_MARGIN;
        let mut banners = Banners::new();
        banners.shown(1, t0, "old");
        banners.shown(2, t0 + Duration::from_secs(4), "first");
        // Shown again for the same capture: one banner, the newer.
        banners.shown(2, t0 + Duration::from_secs(5), "again");
        banners.shown(3, t0 + Duration::from_secs(6), "new");
        // Capture 1's banner went to the notification centre a second ago: left alone.
        let taken: Vec<_> = banners
            .take_on_screen(t0 + Duration::from_secs(7), stays)
            .into_iter()
            .map(|(c, _, t)| (c, t))
            .collect();
        assert_eq!(taken, vec![(2, "again"), (3, "new")]);
        // A second capture hides nothing again.
        assert!(
            banners
                .take_on_screen(t0 + Duration::from_secs(8), stays)
                .is_empty()
        );
        banners.shown(4, t0 + Duration::from_secs(9), "removed");
        banners.forget(4);
        assert!(
            banners
                .take_on_screen(t0 + Duration::from_secs(10), stays)
                .is_empty()
        );
    }

    fn notice(note: PreviewNote, auto_save: bool) -> Notice {
        Notice {
            receipt: None,
            capture: 7,
            note,
            auto_save,
            picture: Arc::new(Bitmap::new(Size { w: 4, h: 4 })),
            copied_at: None,
            clip: None,
        }
    }

    /// Hold the worker at its inbox. No COM registration or desktop is needed.
    pub(super) fn queued_notifier() -> (WindowsNotifier, Receiver<Job>) {
        let (jobs, inbox) = mpsc::channel();
        let (_, ended) = mpsc::channel();
        let notifier = WindowsNotifier {
            jobs: Some(jobs),
            waiting: Vec::new(),
            ended,
            on_refused: Arc::new(|_| {}),
            available: Arc::new(AtomicBool::new(true)),
            gate: Arc::new(Gate::default()),
        };
        (notifier, inbox)
    }

    #[test]
    fn an_ordinary_notice_queued_before_notifier_start_fails_is_returned_for_the_card() {
        let dir = crate::fixtures::test_dir("notify-start-fail");
        let (fail, wait) = mpsc::channel();
        let (returned, cards) = mpsc::channel();
        let mut notifier = WindowsNotifier::start_with(
            &dir,
            "test",
            Arc::new(|_| {}),
            Box::new(move |n| returned.send((n.capture, n.clip.is_some())).unwrap()),
            move || {
                let _ = wait.recv();
                Err(snip_win::WinError::new(
                    "test: toasts unavailable",
                    windows::Win32::Foundation::E_FAIL.0,
                ))
            },
        )
        .unwrap();
        let ordinary = || notice(PreviewNote::None, true);
        notifier.show(ordinary());
        notifier.withdraw(7);
        notifier.show(ordinary());
        let mut clip = ordinary();
        clip.capture = 8;
        clip.clip = Some(ClipNotice::Saved {
            path: PathBuf::from("recording.mp4"),
            thumbnail: None,
            warning: None,
        });
        notifier.show(clip);
        let (ended, receipts) = mpsc::channel();
        let mut error = notice(
            PreviewNote::SaveFailed {
                reason: "full".into(),
                kind: SaveFailure::DiskFull,
            },
            true,
        );
        error.capture = 9;
        error.receipt = Some(Receipt::new(move |ok| ended.send(ok).unwrap()));
        notifier.show(error);

        fail.send(()).unwrap();
        notifier.ended.recv_timeout(Duration::from_secs(5)).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        assert!(!notifier.available());
        assert_eq!(receipts.try_iter().collect::<Vec<_>>(), [false]);
        // A show that checked availability just before the worker failed
        // can also arrive after its inbox has closed.
        let mut late = ordinary();
        late.capture = 10;
        notifier.show(late);
        notifier.gate.end();
        notifier.show(ordinary());
        assert_eq!(
            cards.try_iter().collect::<Vec<_>>(),
            [(7, false), (8, true), (10, false)]
        );
    }

    #[test]
    fn withdrawing_a_queued_notice_frees_its_picture_before_the_worker_resumes() {
        let (mut notifier, inbox) = queued_notifier();
        let mut pictures = Vec::new();
        for capture in 1..=12 {
            if capture > KEPT as u64 {
                notifier.withdraw(capture - KEPT as u64);
            }
            let mut n = notice(PreviewNote::None, false);
            n.capture = capture;
            pictures.push(Arc::downgrade(&n.picture));
            notifier.show(n);
        }
        let held: Vec<_> = pictures
            .iter()
            .enumerate()
            .filter(|(_, picture)| picture.strong_count() > 0)
            .map(|(i, _)| i + 1)
            .collect();
        assert_eq!(held, [10, 11, 12]);
        let withdrawn: Vec<_> = inbox
            .try_iter()
            .filter_map(|job| match job {
                Job::Withdraw(id) => Some(id),
                _ => None,
            })
            .collect();
        // Always remove an earlier visible copy from the notification centre too.
        assert_eq!(withdrawn, (1..=9).collect::<Vec<_>>());
        assert!(pictures.iter().all(|p| p.strong_count() == 0));
    }

    #[test]
    fn a_withdrawal_during_the_final_check_stops_this_notice_and_spares_newer_ones() {
        let (mut notifier, inbox) = queued_notifier();
        notifier.show(notice(PreviewNote::None, false));
        let Job::Show(first, locks) = inbox.try_recv().unwrap() else {
            unreachable!()
        };
        let being_shown = first.take().unwrap();
        notifier.show(notice(PreviewNote::CopyFailed, false));
        notifier.show(notice(PreviewNote::None, true));
        assert_eq!(first.pass(&notifier.gate, locks, || Some(false)), Pass::Go);
        let gate = Arc::clone(&notifier.gate);
        let pass = first.pass(&gate, locks, || {
            notifier.withdraw(7);
            Some(false)
        });
        assert_eq!(pass, Pass::Withdrawn);
        notifier.show(notice(PreviewNote::None, false));
        assert_eq!(being_shown.capture, 7);
        let mut jobs = inbox.try_iter();
        for _ in 0..2 {
            assert!(matches!(jobs.next(), Some(Job::Show(n, _)) if n.take().is_none()));
        }
        assert!(matches!(jobs.next(), Some(Job::Withdraw(7))));
        let Some(Job::Show(new, _)) = jobs.next() else {
            unreachable!()
        };
        assert_eq!(new.take().unwrap().capture, 7);
        assert!(new.take().is_none());
        assert!(jobs.next().is_none());
    }

    #[test]
    fn a_recording_s_notice_is_its_title_with_copy_and_open_folder() {
        let mut n = notice(PreviewNote::None, true);
        n.clip = Some(ClipNotice::Saved {
            path: PathBuf::from(r"D:\v\Screen Recording 1.mp4"),
            thumbnail: None,
            warning: None,
        });
        let picture = Path::new(r"D:\data\notifications\s-7.png");
        let xml = notice_xml(&n, "s", Some(picture));
        // The title is the whole message.
        assert!(
            xml.contains("<text>Screen recording saved</text></binding>"),
            "{xml}"
        );
        assert_eq!(xml.matches("<text>").count(), 1, "{xml}");
        // The body plays the clip; the buttons are Copy, then Open folder, and no Open.
        assert!(xml.contains("launch=\"clip:s:7\""));
        assert!(
            xml.contains(
                "<actions><action activationType=\"foreground\" content=\"Copy\" \
                 arguments=\"copyfile:s:7\"/><action activationType=\"foreground\" \
                 content=\"Open folder\" arguments=\"folder:s:7\"/></actions>"
            ),
            "{xml}"
        );
        assert!(!xml.contains("content=\"Open\""), "{xml}");
        // The thumbnail, from the picture file made of it.
        assert!(xml.contains(
            "<image placement=\"hero\" src=\"file:///D:/data/notifications/s-7.png\" \
             alt=\"Screen recording\"/>"
        ));
        // The path itself never goes into the notification.
        assert!(!xml.contains("Screen Recording 1"));
        assert!(!xml.contains("Mark up"));

        // Auto-save off: the clip was copied, nothing claims it was saved, and there is no
        // folder to open.
        n.auto_save = false;
        let xml = notice_xml(&n, "s", Some(picture));
        assert!(
            xml.contains("<text>Screen recording copied to clipboard</text>"),
            "{xml}"
        );
        assert!(xml.contains(
            "<text>Automatic save is turned off. This copy is deleted after a day.</text>"
        ));
        assert!(!xml.contains("saved"), "{xml}");
        assert!(xml.contains("launch=\"clip:s:7\""));
        assert!(
            xml.contains(
                "<actions><action activationType=\"foreground\" content=\"Copy\" \
                 arguments=\"copyfile:s:7\"/></actions>"
            ),
            "{xml}"
        );
        assert!(!xml.contains("folder:s:7"), "{xml}");
    }

    /// `s` as the notification's XML writes it.
    fn escaped(s: &str) -> String {
        s.replace('&', "&amp;").replace('\'', "&apos;")
    }

    /// A clip saved after a problem (a stop, or no sound): the notification says the
    /// warning, word for word what the card says, and keeps the picture and the buttons.
    #[test]
    fn a_recording_s_notice_with_a_warning_says_what_the_card_says() {
        use crate::record_flow::{
            ENCODER_FAILED, STOPPED_TITLE, WITHOUT_SOUND, WITHOUT_SOUND_TITLE,
        };
        let warnings = [
            ClipWarning::new(WITHOUT_SOUND_TITLE, WITHOUT_SOUND),
            ClipWarning::new(STOPPED_TITLE, ENCODER_FAILED),
        ];
        for warning in warnings {
            let mut n = notice(PreviewNote::None, true);
            n.clip = Some(ClipNotice::Saved {
                path: PathBuf::from(r"D:\v\Screen Recording 1.mp4"),
                thumbnail: None,
                warning: Some(warning),
            });
            let xml = notice_xml(&n, "s", Some(Path::new(r"D:\data\notifications\s-7.png")));
            let card = PreviewNote::ClipSaved {
                warning: Some(warning),
                temporary: false,
            };
            let (title, line) = snip_render::preview_lines(&card, true);
            assert_eq!((title, line), (warning.title, warning.line));
            let text = format!(
                "<text>{}</text><text>{}</text>",
                escaped(title),
                escaped(line)
            );
            assert!(xml.contains(&text), "{xml}");
            assert!(!xml.contains("Screen recording saved"));
            assert!(xml.contains("<image placement=\"hero\""));
            assert!(xml.contains("launch=\"clip:s:7\""));
            assert!(
                xml.contains(
                    "content=\"Copy\" arguments=\"copyfile:s:7\"/><action \
                     activationType=\"foreground\" content=\"Open folder\" \
                     arguments=\"folder:s:7\"/></actions>"
                ),
                "{xml}"
            );
            assert!(!xml.contains("content=\"Open\""), "{xml}");
        }
    }

    /// A recording that left no clip: its title and line, no picture, no action, and a
    /// click on it hands nothing to act on.
    #[test]
    fn a_recording_s_error_has_its_title_and_line_and_no_actions() {
        use crate::record_flow::{DISK_FULL, STOPPED_TITLE};
        let mut n = notice(PreviewNote::None, true);
        n.clip = Some(ClipNotice::Message {
            title: STOPPED_TITLE,
            line: DISK_FULL,
        });
        let xml = notice_xml(&n, "s", None);
        assert!(
            xml.contains(
                "<text>Recording stopped</text><text>Free up some disk space, then try \
                 again.</text>"
            ),
            "{xml}"
        );
        assert!(xml.contains("launch=\"\""));
        assert!(!xml.contains("<actions>"));
        assert!(!xml.contains("<image"));
    }

    #[test]
    fn launch_arguments_round_trip_and_others_are_refused() {
        assert_eq!(launch_args("1a2b-3c", 42, Click::Open), "open:1a2b-3c:42");
        assert_eq!(launch_args("s", 9, Click::CopyFile), "copyfile:s:9");
        for click in [
            Click::Open,
            Click::SaveElsewhere,
            Click::Clip,
            Click::Folder,
            Click::CopyFile,
        ] {
            let a = launch_args("1a2b-3c", 42, click);
            assert_eq!(parse_launch(&a), Some(("1a2b-3c", 42, click)), "{a}");
        }
        for bad in [
            "",
            "open",
            "open::3",
            "open:x:",
            "open:x:-1",
            "edit:x:3",
            "open:x:3:4",
            "clips:s:9",
            "Folder:s:9",
            "copy:s:9",
            "play:s:9",
        ] {
            assert_eq!(parse_launch(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_capture_that_went_well_says_snipping_tools_lines() {
        let path = Path::new(r"D:\data\notifications\s-7.png");
        let xml = notice_xml(&notice(PreviewNote::None, true), "s", Some(path));
        assert!(xml.contains("<text>Screenshot copied to clipboard</text>"));
        assert!(xml.contains("<text>Automatically saved to screenshots folder.</text>"));
        assert!(xml.contains(
            "<image placement=\"hero\" src=\"file:///D:/data/notifications/s-7.png\" \
             alt=\"Captured screen area\"/>"
        ));
        assert!(xml.contains("launch=\"open:s:7\""));
        assert!(xml.contains("content=\"Mark up\" arguments=\"open:s:7\""));
        assert!(!xml.contains("Save elsewhere"));
        let off = notice_xml(&notice(PreviewNote::None, false), "s", None);
        assert!(off.contains("<text>Automatic save is turned off.</text>"));
        assert!(!off.contains("<image"));
    }

    #[test]
    fn errors_say_what_the_card_says() {
        let failed = PreviewNote::SaveFailed {
            reason: "disk full".to_owned(),
            kind: SaveFailure::DiskFull,
        };
        let xml = notice_xml(&notice(failed, true), "s", None);
        // A full disk.
        assert!(xml.contains("<text>Couldn\u{2019}t automatically save screenshot</text>"));
        assert!(xml.contains("<text>Free up some disk space, then try again.</text>"));
        let save = xml.find("content=\"Save elsewhere\" arguments=\"save:s:7\"");
        let open = xml.find("content=\"Mark up\"");
        assert!(save.is_some() && save < open, "{xml}");
        assert!(!xml.contains("disk full"));
        let copy = notice_xml(&notice(PreviewNote::CopyFailed, false), "s", None);
        assert!(copy.contains("<text>Couldn\u{2019}t copy that image</text>"));
        let black = notice_xml(&notice(PreviewNote::MaybeProtected, false), "s", None);
        assert!(black.contains("<text>This area may be protected and came out black.</text>"));
    }

    /// Once a newer capture is kept, an older one no longer holds its
    /// whole picture (only a PNG of it, or the PNG file it was saved to), and a click on its
    /// notification still gets that very picture.
    #[test]
    fn an_older_capture_lets_its_picture_go_and_still_opens_with_it() {
        let picture = |seed: u8| {
            let size = Size { w: 37, h: 23 };
            let mut b = Bitmap::new(size);
            for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let v = (i as u8).wrapping_mul(seed);
                *px = [v, v.wrapping_add(seed), 255 - v, 0xff];
            }
            Arc::new(b)
        };
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-kept-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("saved.png");
        let (unsaved, saved) = (picture(3), picture(7));
        std::fs::write(&file, snip_output::encode_png(&saved)).unwrap();

        let mut kept = KeptCaptures::default();
        kept.keep(Kept::new(1, Arc::clone(&unsaved), None, true));
        kept.keep(Kept::new(2, Arc::clone(&saved), Some(file.clone()), true));
        assert!(kept.get(2).unwrap().holds_whole(), "the newest");
        assert!(!kept.get(1).unwrap().holds_whole());
        kept.keep(Kept::new(3, picture(9), None, true));
        assert!(!kept.get(2).unwrap().holds_whole());

        let opened = kept.get(1).unwrap().picture().get().unwrap();
        assert!(*opened == *unsaved);
        // The PNG is made: nothing but this test holds the whole picture any more.
        assert_eq!(Arc::strong_count(&unsaved), 1);
        let opened = kept.get(2).unwrap().picture().get().unwrap();
        assert!(*opened == *saved);
        assert_eq!(Arc::strong_count(&saved), 1);
        // A second click opens it again.
        let again = kept.get(1).unwrap().picture().get().unwrap();
        assert!(*again == *unsaved);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn evicting_a_notification_stops_compression_unless_a_click_still_needs_it() {
        let limit = Duration::from_secs(5);
        for clicked in [true, false] {
            let original = Arc::new(Bitmap::new(Size { w: 17, h: 13 }));
            let mut kept = Kept::new(1, Arc::clone(&original), None, true);
            let (send, stage) = mpsc::channel();
            let (resume, wait) = mpsc::channel();
            kept.let_go_with(move |source, stop| {
                send.send(stop()).unwrap();
                wait.recv_timeout(limit).unwrap();
                let png = snip_output::encode::encode_png_fast(source, stop);
                send.send(png.is_none()).unwrap();
                png
            });
            assert!(!stage.recv_timeout(limit).unwrap());
            let click = clicked.then(|| kept.picture());
            drop(kept);
            resume.send(()).unwrap();
            let cancelled = stage.recv_timeout(limit).unwrap();
            assert_eq!(cancelled, !clicked);
            if let Some(click) = click {
                assert_eq!(click.get().unwrap(), original);
            }
        }
    }

    #[test]
    fn failed_compression_keeps_the_original_for_every_click() {
        let original = Arc::new(Bitmap::new(Size { w: 4, h: 2 }));
        let mut kept = Kept::new(1, Arc::clone(&original), None, true);
        kept.let_go_with(|_, _| None);
        for _ in 0..2 {
            assert!(Arc::ptr_eq(&original, &kept.picture().get().unwrap()));
        }
    }

    /// C3 (b): an older capture with no saved PNG takes the clipboard's PNG of its picture
    /// instead of encoding it a second time.
    #[test]
    fn an_older_capture_holds_the_clipboards_png_without_encoding_again() {
        let size = Size { w: 21, h: 13 };
        let mut b = Bitmap::new(size);
        for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *px = [i as u8, 40, 200, 0xff];
        }
        let picture = Arc::new(b);
        let png = Arc::new(snip_output::encode::encode_png_fast(&picture, || false).unwrap());
        let mut kept = KeptCaptures::default();
        kept.keep(
            Kept::new(1, Arc::clone(&picture), None, true)
                .with_clip_png(ClipPng::made(Arc::clone(&png))),
        );
        kept.keep(Kept::new(2, Arc::new(Bitmap::new(size)), None, true));
        let older = kept.get_mut(1).unwrap();
        // The same bytes, at once: no encoding thread was started.
        assert!(older.holds_png(&png));
        assert_eq!(
            Arc::strong_count(&picture),
            1,
            "the whole picture is let go"
        );
        assert!(*older.picture().get().unwrap() == *picture);
    }

    #[test]
    fn only_the_last_captures_are_kept_and_the_one_that_goes_is_named() {
        let mut kept = KeptCaptures::default();
        let k = |id| Kept::new(id, Arc::new(Bitmap::new(Size { w: 1, h: 1 })), None, true);
        for id in 1..=KEPT as u64 {
            assert_eq!(kept.keep(k(id)), None);
        }
        // The same capture again (a failed save's second notification) takes no room.
        kept.get_mut(2).unwrap().saved = Some(PathBuf::from("a.png"));
        assert_eq!(kept.keep(k(2)), None);
        assert_eq!(kept.get(2).unwrap().saved, Some(PathBuf::from("a.png")));
        assert_eq!(kept.keep(k(10)), Some(1));
        assert!(kept.get(1).is_none() && kept.get(10).is_some());
    }

    #[test]
    fn the_picture_is_2_to_1_with_the_capture_framed_inside() {
        let mut white = Bitmap::new(Size { w: 1600, h: 1000 });
        white.bgra.fill(255);
        let hero = hero_picture(&white);
        assert_eq!(hero.size, HERO);
        let px = |x: u32, y: u32| hero.pixel(x, y).unwrap();
        let white_at = |x: u32, y: u32| px(x, y)[0] == 255;
        // The capture's edges, found on the middle row and column.
        let left = (0..HERO.w).find(|&x| white_at(x, HERO.h / 2)).unwrap();
        let top = (0..HERO.h).find(|&y| white_at(HERO.w / 2, y)).unwrap();
        let bottom = (0..HERO.h)
            .rev()
            .find(|&y| white_at(HERO.w / 2, y))
            .unwrap();
        assert_eq!(
            (top, bottom + 1),
            (HERO_TOP, HERO.h - HERO_BOTTOM),
            "fills the height"
        );
        let centred = (HERO.w - 1600 * (bottom + 1 - top) / 1000) / 2;
        assert!(left.abs_diff(centred) <= 1, "centred: {left} vs {centred}");
        assert_eq!(px(0, 0), [0, 0, 0, 0], "transparent margin");
        assert_eq!(
            px(left, top)[0],
            0,
            "the corner is rounded off (only shadow there)"
        );
        let below = px(HERO.w / 2, bottom + 4);
        assert!(
            below[3] > 0 && below[0] == 0,
            "a dark, soft shadow under it: {below:?}"
        );
    }

    /// [`hero_picture`] as it was before the inside of the rounded shape skipped the square
    /// root, opaque pixels skipped the blend and rounding skipped `roundf`: the reference.
    fn hero_picture_reference(capture: &Bitmap) -> Bitmap {
        let fit = Size {
            w: HERO.w - 2 * HERO_SIDE,
            h: HERO.h - HERO_TOP - HERO_BOTTOM,
        };
        let pic = thumbnail(capture, fit);
        let (pw, ph) = (pic.size.w, pic.size.h);
        let (x0, y0) = ((HERO.w - pw) / 2, HERO_TOP + (fit.h - ph) / 2);
        let (w, h) = (HERO.w as usize, HERO.h as usize);
        let mut shadow = vec![0f32; w * h];
        for y in 0..ph {
            for x in 0..pw {
                let (sx, sy) = ((x0 + x) as usize, (y0 + y + SHADOW_DROP) as usize);
                if sy < h {
                    shadow[sy * w + sx] = corner_coverage(x, y, pw, ph);
                }
            }
        }
        let mut tmp = vec![0f32; w * h];
        let mut col_sum = vec![0f32; w];
        for _ in 0..3 {
            box_blur(&mut shadow, &mut tmp, &mut col_sum, w, h, SHADOW_BLUR);
        }
        let mut out = Bitmap::new(HERO);
        for (i, a) in shadow.iter().enumerate() {
            out.bgra[i * 4 + 3] = (a * SHADOW_ALPHA).round().clamp(0.0, 255.0) as u8;
        }
        for y in 0..ph {
            for x in 0..pw {
                let c = corner_coverage(x, y, pw, ph);
                if c <= 0.0 {
                    continue;
                }
                let s = ((y * pw + x) * 4) as usize;
                let d = (((y0 + y) as usize) * w + (x0 + x) as usize) * 4;
                let src_a = f32::from(pic.bgra[s + 3]) / 255.0 * c;
                for k in 0..4 {
                    let src = f32::from(pic.bgra[s + k]) * c;
                    let dst = f32::from(out.bgra[d + k]);
                    out.bgra[d + k] = (src + dst * (1.0 - src_a)).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        out
    }

    /// The notification's picture is byte for byte the reference's, for captures whose
    /// thumbnails are tiny (the corners' radius clamped to half a side, one-pixel strips),
    /// exactly the fit, or scaled down, wide or tall, opaque, partly transparent (freeform
    /// cuts, gaps between monitors) or both.
    #[test]
    fn the_picture_is_the_same_as_the_reference_s() {
        let mut seed = 0x9e37_79b9_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let sizes = [
            (1, 1),
            (1, 300),
            (300, 1),
            (2, 2),
            (3, 7),
            (27, 29),
            (28, 28),
            (29, 30),
            (100, 61),
            (708, 340),
            (709, 341),
            (1500, 900),
            (400, 2000),
            (2400, 150),
        ];
        for (w, h) in sizes {
            for kind in 0..3 {
                let mut b = Bitmap::new(Size { w, h });
                for px in b.bgra.as_chunks_mut::<4>().0 {
                    let r = next();
                    let a = match kind {
                        0 => 255,
                        1 => [0, 255, 255, 128, 1, 254][(r % 6) as usize],
                        _ => (r >> 24) as u8,
                    };
                    let c = |v: u32| ((v & 0xff) * u32::from(a) / 255) as u8;
                    *px = [c(r >> 2), c(r >> 9), c(r >> 15), a];
                }
                assert!(
                    hero_picture(&b).bgra == hero_picture_reference(&b).bgra,
                    "{w} x {h}, kind {kind}"
                );
            }
        }
    }

    #[test]
    fn a_capture_that_fits_the_notification_lends_its_pixels() {
        let b = Bitmap::new(HERO_FIT);
        assert!(std::ptr::eq(hero_thumbnail(&b).as_ref(), &b));
    }

    #[test]
    fn shadow_cache_reuses_mask_and_updates_on_size_change() {
        let make = |w: u32, h: u32, v: u8| {
            let mut b = Bitmap::new(Size { w, h });
            for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let c = v.wrapping_add((i % 97) as u8);
                *px = [c, c / 2, 255 - c, 255];
            }
            b
        };
        let a1 = make(640, 340, 10);
        let a2 = make(640, 340, 90);
        let b1 = make(400, 300, 50);

        // Cold fill -> warm hit (same size) -> size change -> warm hit (new size).
        HERO_SHADOW.with(|s| *s.borrow_mut() = None);
        assert_eq!(hero_picture(&a1).bgra, hero_picture_reference(&a1).bgra);
        HERO_SHADOW.with(|s| assert_eq!(s.borrow().as_ref().map(|c| c.size), Some(a1.size)));
        assert_eq!(hero_picture(&a2).bgra, hero_picture_reference(&a2).bgra);
        assert_eq!(hero_picture(&b1).bgra, hero_picture_reference(&b1).bgra);
        HERO_SHADOW.with(|s| assert_eq!(s.borrow().as_ref().map(|c| c.size), Some(b1.size)));
    }

    /// The notification's PNG holds the same pixels as the file encoder's PNG of the same
    /// picture, for a capture's picture and a recording's (with its badge).
    #[test]
    fn the_picture_s_png_has_the_file_encoder_s_pixels() {
        let mut b = Bitmap::new(Size { w: 900, h: 500 });
        for (i, px) in b.bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = (i * 7 % 251) as u8;
            *px = [v, v / 2, 255 - v, 255];
        }
        let mut badged = hero_picture(&b);
        draw_play_badge(&mut badged);
        for hero in [hero_picture(&b), badged] {
            let fast = hero_png(&hero);
            let file = snip_output::encode_png(&hero);
            assert!(!fast.is_empty());
            let decode = |png: &[u8]| snip_output::encode::decode_png(png).unwrap().bgra;
            assert!(decode(&fast) == decode(&file));
        }
    }

    /// `round_to_u8` gives `round().clamp(0, 255) as u8`'s byte: around every integer and
    /// half (a few ulps either side), past both ends, for negative zero and infinities, and
    /// for spread values.
    #[test]
    fn rounding_to_a_byte_matches_round_and_clamp() {
        let reference = |x: f32| x.round().clamp(0.0, 255.0) as u8;
        let mut values = vec![
            -0.0,
            0.0,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MIN_POSITIVE,
        ];
        for k in -2..=258 {
            for centre in [k as f32, k as f32 + 0.5] {
                for step in -40i32..=40 {
                    let bits = centre.to_bits() as i64 + i64::from(step);
                    if let Ok(bits) = u32::try_from(bits) {
                        values.push(f32::from_bits(bits));
                    }
                }
            }
        }
        // Every tie, integer edge and clamp end is probed above; a sweep between them.
        values.extend((0..2_000).map(|i| i as f32 * 0.137 - 3.0));
        for x in values {
            assert_eq!(round_to_u8(x), reference(x), "{x:e} ({:#x})", x.to_bits());
        }
    }

    /// A recording's picture carries a play badge in the middle of its frame: a dark disc
    /// that shows on a white frame, a light rim that shows on a black one, a white
    /// triangle; the rest of the picture is untouched.
    #[test]
    fn a_recording_s_picture_has_a_play_badge_on_any_frame() {
        let frame = |v: u8| {
            let mut b = Bitmap::new(Size { w: 1600, h: 1000 });
            b.bgra.fill(v);
            hero_picture(&b)
        };
        let (cx, cy) = (BADGE_CENTRE.0 as u32, BADGE_CENTRE.1 as u32);
        let r = BADGE_RADIUS as u32;
        let mut white = frame(255);
        let plain = white.clone();
        draw_play_badge(&mut white);
        let px = |b: &Bitmap, x: u32, y: u32| b.pixel(x, y).unwrap();
        // Inside the disc, left of the triangle: darkened, still opaque.
        let disc = px(&white, cx - r * 3 / 4, cy);
        assert!(disc[0] < 140 && disc[3] == 255, "dark disc: {disc:?}");
        // The triangle's middle: white.
        assert_eq!(px(&white, cx + 2, cy), [255; 4]);
        // Away from the badge: as it was.
        assert_eq!(px(&white, cx - 3 * r, cy), px(&plain, cx - 3 * r, cy));
        assert_eq!(px(&white, 0, 0), px(&plain, 0, 0));

        let mut black = frame(0);
        draw_play_badge(&mut black);
        let rim = px(&black, cx - r - 1, cy);
        assert!(rim[0] > 40, "a light rim on a black frame: {rim:?}");
        assert_eq!(px(&black, cx + 2, cy), [255; 4]);
    }

    #[test]
    fn pictures_have_a_name_per_capture_in_their_own_folder() {
        assert_eq!(
            picture_path(Path::new(r"D:\d"), "s", 3),
            Path::new(r"D:\d\notifications\s-3.png")
        );
    }

    /// The notification on the real screen: Windows takes it, it shows
    /// within a second, and a click on it reaches the activator with its arguments. Needs
    /// the installed snip's Start menu shortcut (app ID and activator CLSID) and no other
    /// snip running (its activator would take the click). Not over the test pattern:
    /// Windows holds notifications back while a full-screen window is in front.
    /// `SNIP_NOTIFY_SHOTS=<folder>` keeps pictures of Windows' notification window only (its
    /// own rectangle), for a person to look at.
    #[test]
    #[ignore = "shows a Windows notification on screen and clicks it"]
    fn notification_on_screen_shows_and_a_click_reaches_core() {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

        // SAFETY: plain call, before any window of this process exists.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let shots = std::env::var_os("SNIP_NOTIFY_SHOTS").map(PathBuf::from);
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-notify-screen-{}", std::process::id()));
        let (tx, clicks) = mpsc::channel::<String>();
        let tx = std::sync::Mutex::new(tx);
        let sink: ClickSink = Arc::new(move |args| {
            if let Ok(t) = tx.lock() {
                let _ = t.send(args);
            }
        });
        let mut notifier = WindowsNotifier::start(&dir, "screen", sink, Box::new(|_| {})).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        assert!(notifier.available(), "Windows refused the notifier");

        let rect_of = |h: HWND| {
            let mut r = RECT::default();
            // SAFETY: `r` is a valid out pointer.
            unsafe { GetWindowRect(h, &mut r) }.map(|()| r).ok()
        };
        // The notification is the visible top-level window that was not there before it
        // (its title is in the user's language, so it is not looked up by name).
        let wait_for = |what: &str, before: &[(isize, String, String)]| {
            let start = Instant::now();
            loop {
                let fresh: Vec<_> = visible_windows()
                    .into_iter()
                    .filter(|w| !before.iter().any(|b| b.0 == w.0))
                    .collect();
                if let Some(w) = fresh
                    .iter()
                    .find(|w| w.1.contains("CoreWindow"))
                    .or(fresh.first())
                {
                    eprintln!("notification: window class {:?} title {:?}", w.1, w.2);
                    // Only Windows' own notification window is ever saved as a picture.
                    return (
                        HWND(w.0 as *mut _),
                        ms_since(start),
                        w.1.contains("CoreWindow"),
                    );
                }
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "{what}: no new window appeared"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        };

        // A capture that went well, auto-save off.
        let before = visible_windows();
        let handed = Instant::now();
        notifier.show(Notice {
            receipt: None,
            capture: 1,
            note: PreviewNote::None,
            auto_save: false,
            picture: Arc::new(stripes(Size { w: 1600, h: 900 })),
            copied_at: Some(Instant::now()),
            clip: None,
        });
        // Answered right after the Show (one worker, in order): a few ms.
        let (reply, count) = mpsc::channel();
        notifier.send(Job::CountInCentre(reply));
        eprintln!(
            "notification: the app's in the notification centre after the first: {:?}",
            count.recv_timeout(Duration::from_secs(2)).ok().flatten()
        );
        let (h, _, shell) = wait_for("first", &before);
        let ms = ms_since(handed);
        eprintln!("notification: on screen {ms:.1} ms after the hand-over");
        std::thread::sleep(Duration::from_millis(800));
        let r = rect_of(h).unwrap();
        eprintln!(
            "notification: window {}x{} at {},{}",
            r.right - r.left,
            r.bottom - r.top,
            r.left,
            r.top
        );
        if let (Some(folder), true) = (&shots, shell) {
            save_rect(&folder.join("notification-ok.png"), r);
        }

        // A click on its body (above the button) opens that capture.
        click((r.left + r.right) / 2, r.top + (r.bottom - r.top) * 2 / 5);
        let args = clicks
            .recv_timeout(Duration::from_secs(5))
            .expect("the click never reached the activator");
        assert_eq!(args, "open:screen:1");

        // A failed save: its own text and "Save elsewhere"; no warning sign.
        std::thread::sleep(Duration::from_millis(800));
        let before = visible_windows();
        notifier.show(Notice {
            receipt: None,
            capture: 2,
            note: PreviewNote::SaveFailed {
                reason: "test".to_owned(),
                kind: SaveFailure::Other,
            },
            auto_save: true,
            picture: Arc::new(stripes(Size { w: 600, h: 900 })),
            copied_at: None,
            clip: None,
        });
        let (h, ms, shell) = wait_for("second", &before);
        eprintln!("notification: second on screen {ms:.1} ms after the hand-over");
        std::thread::sleep(Duration::from_millis(800));
        if let (Some(folder), Some(r), true) = (&shots, rect_of(h), shell) {
            save_rect(&folder.join("notification-save-failed.png"), r);
        }
        notifier.withdraw(2);
        drop(notifier);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The top-level windows on the screen (visible and not cloaked): handle, class, title.
    fn visible_windows() -> Vec<(isize, String, String)> {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowTextW, IsWindowVisible,
        };
        use windows::core::BOOL;
        unsafe extern "system" fn each(h: HWND, out: LPARAM) -> BOOL {
            // SAFETY: `out` is the Vec passed below, alive for the whole EnumWindows call.
            let list = unsafe { &mut *(out.0 as *mut Vec<(isize, String, String)>) };
            // SAFETY: plain calls into buffers of the given length.
            unsafe {
                let mut cloaked = 0u32;
                let _ = windows::Win32::Graphics::Dwm::DwmGetWindowAttribute(
                    h,
                    windows::Win32::Graphics::Dwm::DWMWA_CLOAKED,
                    (&raw mut cloaked).cast(),
                    4,
                );
                // A cloaked window is not on the screen; Windows' notification window is
                // kept that way between notifications.
                if IsWindowVisible(h).as_bool() && cloaked == 0 {
                    let mut class = [0u16; 256];
                    let mut title = [0u16; 256];
                    let c = GetClassNameW(h, &mut class).max(0) as usize;
                    let t = GetWindowTextW(h, &mut title).max(0) as usize;
                    list.push((
                        h.0 as isize,
                        String::from_utf16_lossy(&class[..c]),
                        String::from_utf16_lossy(&title[..t]),
                    ));
                }
            }
            BOOL(1)
        }
        let mut list: Vec<(isize, String, String)> = Vec::new();
        // SAFETY: the callback only touches `list` during the call.
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut list as *mut _ as isize)) };
        list
    }

    /// Diagonal stripes, opaque, as a stand-in capture.
    fn stripes(size: Size) -> Bitmap {
        let mut b = Bitmap::new(size);
        for y in 0..size.h {
            for x in 0..size.w {
                let i = ((y * size.w + x) * 4) as usize;
                let on = ((x + y) / 40) % 2 == 0;
                let px = if on {
                    [0xef, 0x8d, 0x5b, 0xff]
                } else {
                    [0xf2, 0xa3, 0x7a, 0xff]
                };
                b.bgra[i..i + 4].copy_from_slice(&px);
            }
        }
        b
    }

    fn click(x: i32, y: i32) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEINPUT,
            SendInput,
        };
        use windows::Win32::UI::WindowsAndMessaging::SetCursorPos;
        let button = |flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        };
        // SAFETY: plain calls; the inputs live through the call.
        unsafe {
            SetCursorPos(x, y).unwrap();
            std::thread::sleep(Duration::from_millis(150));
            SendInput(
                &[button(MOUSEEVENTF_LEFTDOWN), button(MOUSEEVENTF_LEFTUP)],
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }

    /// Saves what the screen shows inside `r` (the notification's own rectangle) as PNG.
    fn save_rect(path: &Path, r: windows::Win32::Foundation::RECT) {
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
            CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC, SRCCOPY,
            SelectObject,
        };
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: GDI calls on handles made here and freed here; `bits` points at w*h*4
        // bytes while the section lives.
        let picture = unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let dib =
                CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            let old = SelectObject(dc, dib.into());
            BitBlt(
                dc,
                0,
                0,
                w,
                h,
                Some(screen),
                r.left,
                r.top,
                SRCCOPY | CAPTUREBLT,
            )
            .unwrap();
            let len = (w * h * 4) as usize;
            let mut bgra = std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec();
            for px in bgra.as_chunks_mut::<4>().0 {
                px[3] = 0xff;
            }
            SelectObject(dc, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            Bitmap {
                size: Size {
                    w: w as u32,
                    h: h as u32,
                },
                bgra,
            }
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(path, snip_output::encode_png(&picture)).unwrap();
    }
}
