//! One capture from confirm to copied and saved, and when to show it.

use super::*;

/// What became of a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyEnd {
    /// It is on the clipboard.
    Copied,
    /// Something was copied after it was asked for, and stays: no failure, nothing to say.
    Newer,
    /// It could not be put there.
    Failed,
}

impl From<&Result<(), snip_output::ClipError>> for CopyEnd {
    fn from(result: &Result<(), snip_output::ClipError>) -> CopyEnd {
        match result {
            Ok(()) => CopyEnd::Copied,
            Err(snip_output::ClipError::Newer) => CopyEnd::Newer,
            Err(_) => CopyEnd::Failed,
        }
    }
}

/// A capture while its preview shows or its save runs.
pub(super) struct LastCapture {
    pub(super) parts: crate::overlay_window::Retained,
    pub(super) id: u64,
    pub(super) bitmap: Arc<Bitmap>,
    /// Where to warn if no card can show. A forced close has its own status toast.
    pub(super) warning_area: Option<Rect>,
    pub(super) copy: CopyEnd,
    pub(super) black: bool,
    /// Another program's window over the area hides itself from captures: its
    /// [`PreviewNote::HidesItself`].
    pub(super) hidden: Option<PreviewNote>,
    /// Why the save failed, and what went wrong in words for the log.
    pub(super) save_failed: Option<(SaveFailure, String)>,
    pub(super) saved: Option<PathBuf>,
    pub(super) saving: bool,
    pub(super) preview_open: bool,
    /// Auto-save was on for this capture (not one saved with "Save as"): the preview's
    /// second line says so.
    pub(super) auto_save: bool,
    /// The corner preview may show. False for an instant capture over a full-screen game,
    /// which shows the toast only.
    pub(super) corner_card: bool,
    /// When the picture reached the clipboard, for the notification's log; taken by the
    /// first notification.
    pub(super) copied_at: Option<Instant>,
    /// The clipboard's PNG, retained only while
    /// Windows notifications may keep it.
    clip_png: Option<snip_output::ClipPng>,
}

/// The overlay delivers a capture on release with Quick markup off, and on Copy or
/// Save as with it on (Esc delivers nothing), so an auto-save is written at capture time
/// or at copy time, of the picture as delivered: Quick markup's drawing painted in, the
/// same picture that goes to the clipboard. Later edits in the editor reach a file only
/// with its Save or Save as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FilePlan {
    /// No file: auto-save is off (the default). The picture is on the clipboard only.
    Nothing,
    /// Save as on the Quick markup toolbar: the dialog asks where, and nothing else is
    /// written.
    AskWhere,
    /// Auto-save, into this folder, named as Snipping Tool names files.
    AutoInto(PathBuf),
    /// Auto-save is on but has nowhere to go (no Screenshots folder is known): the card
    /// says the folder is missing and offers "Save elsewhere".
    Cannot(String),
}

/// The file rule for a capture delivered with Save as (`save_as`) or not, with the
/// `auto_save` setting; `folder` (the screenshots folder) is asked for only when needed.
pub(super) fn file_plan(
    save_as: bool,
    auto_save: bool,
    folder: impl FnOnce() -> Result<PathBuf, String>,
) -> FilePlan {
    if save_as {
        FilePlan::AskWhere
    } else if !auto_save {
        FilePlan::Nothing
    } else {
        match folder() {
            Ok(f) => FilePlan::AutoInto(f),
            Err(reason) => FilePlan::Cannot(reason),
        }
    }
}

impl LastCapture {
    pub(super) fn new(
        id: u64,
        bitmap: Arc<Bitmap>,
        black: bool,
        auto_save: bool,
        corner_card: bool,
    ) -> LastCapture {
        LastCapture {
            parts: None,
            id,
            bitmap,
            warning_area: Some(Rect::default()),
            copy: CopyEnd::Copied,
            black,
            hidden: None,
            save_failed: None,
            saved: None,
            saving: false,
            preview_open: false,
            auto_save,
            corner_card,
            copied_at: None,
            clip_png: None,
        }
    }

    pub(super) fn kept(&self) -> Kept {
        let mut kept = Kept::new(
            self.id,
            Arc::clone(&self.bitmap),
            self.saved.clone(),
            self.corner_card,
        );
        kept.parts = self.parts.clone();
        kept.warning_area = self.warning_area;
        if let Some(png) = &self.clip_png {
            kept = kept.with_clip_png(png.clone());
        }
        kept
    }

    /// The preview gives a failed save priority over copy and capture warnings.
    pub(super) fn note(&self) -> PreviewNote {
        let saved_as = !self.auto_save && self.saved.is_some();
        if let Some((kind, reason)) = &self.save_failed {
            PreviewNote::SaveFailed {
                reason: reason.clone(),
                kind: *kind,
            }
        } else if self.copy == CopyEnd::Failed && saved_as {
            PreviewNote::SavedAfterCopyFailure
        } else if self.copy == CopyEnd::Failed {
            PreviewNote::CopyFailed
        } else if let Some(hidden) = &self.hidden {
            hidden.clone()
        } else if self.black {
            PreviewNote::MaybeProtected
        } else if self.copy == CopyEnd::Newer && saved_as {
            PreviewNote::SavedAfterNewerCopy
        } else if self.copy == CopyEnd::Newer {
            PreviewNote::NewerCopy
        } else if saved_as {
            PreviewNote::SavedAs
        } else {
            PreviewNote::None
        }
    }
}

/// The toast when text (a colour's value, extracted text) can't go on the clipboard: the
/// clip window's words.
pub(super) fn copy_failed_toast() -> ToastSays {
    ToastSays::Say(
        snip_render::ToastKind::Problem,
        crate::record_flow::COPY_FAILED_TITLE,
    )
}

/// A window that waits to show after a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Show {
    Toast,
    Card,
    NotifyFailure(u64),
    Failure(u64),
    SaveWarning(u64, Rect),
    SettingsNotSaved,
}

/// Where the last confirmed capture is on its way to the clipboard. The UI thread never
/// waits for it: later turns of the loop look whether the graphics card has copied the
/// picture back ([`App::poll_reading`]), and the clipboard's thread answers through the
/// mailbox ([`Event::Copied`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Stage {
    /// No capture under way.
    #[default]
    Idle,
    /// The picture of this capture is being read back from the graphics card.
    Reading(u64),
    /// The clipboard's thread has it and has not answered.
    Copying(u64),
    /// The clipboard answered: `true` when the picture is on it.
    Answered(u64, bool),
}

impl Stage {
    /// The picture of capture `id` is read back and handed to the clipboard.
    pub(super) fn read(self, id: u64) -> Stage {
        match self {
            Stage::Reading(r) if r == id => Stage::Copying(id),
            other => other,
        }
    }

    /// The read back failed. When the clipboard already had the capture's block
    /// (`handed`), the copy stands and its answer is still waited for (or came); otherwise
    /// the capture is over.
    fn read_failed(self, handed: bool) -> Stage {
        match self {
            Stage::Copying(_) | Stage::Answered(..) if handed => self,
            _ => Stage::Idle,
        }
    }

    /// The clipboard's answer for capture `id`; `None` when this is not the copy waited for
    /// (an earlier capture's, answering after a new capture was confirmed).
    pub(super) fn answer(self, id: u64, copied: bool) -> Option<Stage> {
        match self {
            Stage::Copying(c) if c == id => Some(Stage::Answered(id, copied)),
            _ => None,
        }
    }

    /// The toast and the card wait: whether they show, and what the card says, depend on
    /// the copy's answer.
    pub(super) fn holds_windows(self) -> bool {
        matches!(self, Stage::Reading(_) | Stage::Copying(_))
    }
}

/// What shows on this turn of the loop: nothing while the copy has not answered (`held`,
/// [`Stage::holds_windows`]), nor while the overlay needs the UI thread (`overlay_busy`):
/// open (a new capture's, or with Quick markup's strip, where they would sit over it), or
/// closing with its exit's frame not yet presented on every monitor. Its exit fade does not
/// hold them: the compositor runs it with no frames of ours, and they show over it the
/// moment the clipboard has the picture. Else the toast first, then the corner card on a
/// later turn, so each turn does little (a Windows notification, only handed to its thread,
/// goes in the toast's turn: [`App::show_waiting`]).
pub(super) fn next_show(toast: bool, card: bool, held: bool, overlay_busy: bool) -> Option<Show> {
    if overlay_busy || held {
        None
    } else if toast {
        Some(Show::Toast)
    } else if card {
        Some(Show::Card)
    } else {
        None
    }
}

/// The milliseconds since `t`.
pub(crate) fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Where the time went after a capture was confirmed, logged once its toast and card have
/// shown (`capture: after confirm`). `*_at_ms` count from the confirmation. `read_ms` runs
/// to the picture being back from the graphics card, `copy_ms` from there to the clipboard's
/// thread having placed it; either is missing if that never happened. `over_fade`: the
/// toast or the card showed while the overlay's exit fade still ran.
pub(super) struct Delivery {
    pub(super) capture: u64,
    pub(super) confirmed: Instant,
    read_ms: Option<f64>,
    copy_ms: Option<f64>,
    /// When the toast started to show, and how long showing it took.
    pub(super) toast: Option<(f64, f64)>,
    /// The toast's show in steps, and whether it was staged while the copy ran
    /// ([`App::stage_toast`]): then only `show_ms` came after the clipboard's answer.
    pub(super) toast_steps: Option<(ShowSteps, bool)>,
    pub(super) card: Option<(f64, f64)>,
    pub(super) over_fade: bool,
}

impl Delivery {
    pub(super) fn log(&self) {
        info!(
            read_ms = self.read_ms,
            copy_ms = self.copy_ms,
            toast_at_ms = self.toast.map(|t| t.0),
            toast_ms = self.toast.map(|t| t.1),
            toast_place_ms = self.toast_steps.map(|s| s.0.place_ms),
            toast_paint_ms = self.toast_steps.map(|s| s.0.paint_ms),
            toast_show_ms = self.toast_steps.map(|s| s.0.show_ms),
            toast_staged = self.toast_steps.map(|s| s.1),
            card_at_ms = self.card.map(|c| c.0),
            card_ms = self.card.map(|c| c.1),
            over_fade = self.over_fade,
            "capture: after confirm"
        );
    }
}

/// What came while the session was locked and shows at the unlock: the newest of each kind,
/// so nothing piles up. A capture's own toast and card wait in [`Waiting`].
#[derive(Default)]
pub(super) struct Held {
    pub(super) toast: Option<(Rect, ToastSays)>,
    /// Told once per file version. A later toast must not displace it before unlock.
    pub(super) settings_not_saved: bool,
    /// A recording's notice, as [`App::show_clip_notice`] takes it.
    pub(super) clip: Option<(u64, ClipNotice, bool)>,
}

/// What a capture says that was finished because something other than the user closed its
/// overlay (a monitor came or went, the session locked).
pub(super) const CLOSED_COPIED: &str = "Capture closed and copied to clipboard";
pub(super) const CLOSED_COPIED_SAVED: &str = "Capture closed, copied and saved";
pub(super) const CLOSED_SAVED: &str = "Capture closed and saved";
pub(super) const CLOSED_NOT_COPIED: &str = "Capture closed, but it couldn\u{2019}t be copied";

/// Such a capture, until its toast says what became of it: once its copy has answered and
/// no save of it runs. Also one whose picture could not be read back after the clipboard
/// was given its block: no picture comes to say it.
pub(super) struct ClosedCapture {
    pub(super) id: u64,
    pub(super) area: Rect,
    /// Its picture could not be read back: nothing is saved, and with `Some(true)` something
    /// should have been.
    pub(super) unread: Option<bool>,
    pub(super) copy: Option<CopyEnd>,
    pub(super) saving: bool,
    pub(super) saved: bool,
}

impl ClosedCapture {
    pub(super) fn new(id: u64, area: Rect) -> ClosedCapture {
        ClosedCapture {
            id,
            area,
            unread: None,
            copy: None,
            saving: false,
            saved: false,
        }
    }
}

/// What a capture whose picture could not be read back says, once its copy ended as `copy`:
/// nothing for a newer copy. `to_save` when it was to be saved too.
fn unread_says(copy: CopyEnd, to_save: bool) -> Option<ToastSays> {
    match copy {
        CopyEnd::Failed => Some(copy_failed_toast()),
        _ if to_save => Some(ToastSays::Say(
            snip_render::ToastKind::Problem,
            crate::editor_window::SAVE_FAILED,
        )),
        CopyEnd::Copied => Some(ToastSays::Copied),
        CopyEnd::Newer => None,
    }
}

/// The toast of such a capture, once its copy has answered. With a newer copy on the
/// clipboard it says only that it was saved, if it was.
fn closed_says(copy: CopyEnd, saved: bool) -> Option<ToastSays> {
    use snip_render::ToastKind;
    let (kind, text) = match (copy, saved) {
        (CopyEnd::Failed, _) => (ToastKind::Problem, CLOSED_NOT_COPIED),
        (CopyEnd::Copied, true) => (ToastKind::Done, CLOSED_COPIED_SAVED),
        (CopyEnd::Copied, false) => (ToastKind::Done, CLOSED_COPIED),
        (CopyEnd::Newer, true) => (ToastKind::Done, CLOSED_SAVED),
        (CopyEnd::Newer, false) => return None,
    };
    Some(ToastSays::Say(kind, text))
}

/// Whether the "copied" toast shows: only when the picture is on the clipboard, and
/// `copied_toast` is on.
pub(super) fn toast_wanted(copy: CopyEnd, screenshots: &Screenshots) -> bool {
    copy == CopyEnd::Copied && screenshots.copied_toast
}

/// Whether the sound plays, as soon as the clipboard's thread answers: only when the picture
/// is on the clipboard, and `sound` is on.
pub(super) fn sound_wanted(copy: CopyEnd, screenshots: &Screenshots) -> bool {
    copy == CopyEnd::Copied && screenshots.sound
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CaptureOutput {
    Image,
    PngFile,
    SaveAs,
}

fn capture_toast(instant: Option<InstantKind>, output: CaptureOutput, saving: bool) -> ToastSays {
    match instant {
        _ if output == CaptureOutput::PngFile => ToastSays::Say(
            snip_render::ToastKind::Done,
            snip_render::TOAST_TEXT_PNG_FILE,
        ),
        Some(InstantKind::Window) if saving => ToastSays::WindowCopiedAndSaved,
        Some(InstantKind::Window) => ToastSays::WindowCopied,
        Some(InstantKind::FullScreen) | None => ToastSays::screenshot(saving),
    }
}

/// A confirmed capture whose picture is still on its way back from the graphics card.
pub(super) struct Reading {
    pub(super) parts: crate::overlay_window::Retained,
    pub(super) id: u64,
    pub(super) coming: Coming,
    /// The selection's bounds, where the toast shows.
    pub(super) bounds: Rect,
    /// Quick markup's drawing (virtual-desktop pixels) and the region it is cut to: painted
    /// into the picture once it is back.
    pub(super) drawing: Option<(Document, Region)>,
    pub(super) output: CaptureOutput,
    pub(super) corner_card: bool,
    /// True when the overlay's background monitor scan already confirmed zero capture-hiding
    /// display-affinity windows over the desktop, so `on_read` can skip a redundant UI scan.
    pub(super) skip_hidden_scan: bool,
    pub(super) started: Instant,
    /// The capture was pinned: its picture is saved as auto-save says and kept as the
    /// pin's PNG, never copied, with no sound, toast or card.
    pub(super) pin: Option<PinId>,
    /// An instant capture with no overlay (PrtScn full-screen or Alt+PrtScn active window).
    pub(super) instant: Option<InstantKind>,
    /// When its copy was asked for: anything copied since stays.
    pub(super) ticket: snip_output::ClipTicket,
    /// The clipboard's block, written straight from the read back ([`ClipTap`]), which the
    /// clipboard gets before the picture is in.
    pub(super) clip: Option<ClipFeed>,
}

/// A capture's way to the clipboard ahead of its picture: the copy writes the clipboard's
/// CF_DIBV5 straight from the mapped read back ([`ClipTap`]), then copies the picture. The
/// block goes to the clipboard on the first turn it is in ([`App::feed_clipboard`]); the
/// picture follows for the PNG, the save, the card and the notification.
pub(super) struct ClipFeed {
    /// Where the copy leaves the written block.
    pub(super) slot: Arc<Mutex<Option<snip_output::DibBlock>>>,
    /// Once the block is handed to the clipboard: where the picture goes for its PNG, and
    /// the clipboard's PNG.
    pub(super) handed: Option<(Rc<DuePicture>, snip_output::ClipPng)>,
    /// The clipboard's answer, when it came before the picture, and when.
    pub(super) answer: Option<(CopyEnd, Instant)>,
}

/// Where a picture goes for the PNG of a block already on the clipboard. The session's end
/// lets go of it ([`drop_due_picture`]): the clipboard then renders without waiting for a
/// picture this thread can no longer send.
pub(super) type DuePicture = RefCell<Option<snip_output::PictureSender>>;

/// Lets go of the picture the clipboard's PNG waits for, if any, so rendering the clipboard
/// at the session's end does not wait for this (blocked) thread.
pub(super) fn drop_due_picture() {
    let Some(due) = DUE_PICTURE.with(|cell| cell.take().upgrade()) else {
        return;
    };
    let sender = due.try_borrow_mut().ok().and_then(|mut s| s.take());
    if sender.is_some() {
        info!("session end: the clipboard's PNG goes without the picture still on its way");
    }
}

/// Writes a capture's CF_DIBV5 from the mapped read back, on the thread that copies it, and
/// leaves it in its [`ClipFeed`]'s slot.
struct ClipTap {
    block: Option<snip_output::DibBlock>,
    slot: Arc<Mutex<Option<snip_output::DibBlock>>>,
    /// Wakes the UI thread to hand the block over.
    wake: snip_win::Wake,
}

impl snip_capture::Tap for ClipTap {
    fn rows(&mut self, size: snip_geometry::Size) -> Option<&mut [u8]> {
        match snip_output::DibBlock::new(size) {
            Ok(block) => self.block = Some(block),
            // The picture then goes to the clipboard as it did before.
            Err(e) => warn!("capture: no block for the clipboard: {e}"),
        }
        self.block.as_mut().map(snip_output::DibBlock::pixels_mut)
    }

    fn done(self: Box<Self>, written: bool) {
        if written && let Some(block) = self.block {
            *self.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(block);
            (self.wake)();
        }
    }
}

impl Reading {
    /// The copy thread is copying its picture and wakes the UI thread when done.
    pub(super) fn copying(&self) -> bool {
        matches!(&self.coming, Coming::Read(rb) if rb.copying())
    }
}

/// How the picture of a [`Reading`] comes.
pub(super) enum Coming {
    /// Copied back from the graphics card, taken once it is there.
    Read(Readback),
    /// Flattened on the graphics card ([`start_flatten_frozen`]), read back asynchronously
    /// so annotated confirms never block the overlay's exit fade.
    Flattened {
        work: Flattening,
        objects: usize,
        started: Instant,
    },
}

/// Past this, a readback is waited for: the graphics card is stuck or gone, and Map then
/// returns at once or reports the lost device.
pub(super) const READ_LIMIT: Duration = Duration::from_secs(1);

/// The note for another program's window over `area` that hides itself from captures (a
/// game in front, for one), if there is one: the capture is made and copied anyway, and
/// its notice says so ([`PreviewNote::HidesItself`]). Never worked around.
fn hidden_from_capture(area: Rect) -> Option<PreviewNote> {
    let started = Instant::now();
    let found = snip_win::hidden_window_over(area)?;
    let black = found.hides == snip_win::Hides::Black;
    warn!(
        pid = found.pid,
        black,
        ms = ms_since(started),
        "capture: a window over the area hides itself from captures"
    );
    let name = snip_render::hidden_window_name(&found.name, found.titled);
    Some(PreviewNote::hides_itself(&name, black))
}

impl App {
    /// Starts delivery of `region` from the frozen screen. The overlay may already have
    /// queued the readback before its exit fade. The graphics card copies the selection
    /// back while the UI thread goes on (an overlay's exit fade keeps its frames); a later
    /// turn takes the picture ([`App::poll_reading`], [`App::on_read`]), hands it to the
    /// clipboard's thread and saves it, and the clipboard's answer ([`App::on_copied`]) lets
    /// the sound, the toast and, when `corner_card`, the preview follow. `save_as` opens the
    /// Save as dialog; otherwise `auto_save` decides. Quick markup's `drawing`, if any, is
    /// painted in on the graphics card first and read back with it ([`flatten_frozen`]), or,
    /// if that fails, into the picture once it is back ([`flatten`]); without one, the
    /// picture goes out as it was read.
    pub(super) fn deliver(
        &mut self,
        region: Region,
        drawing: Option<Document>,
        output: CaptureOutput,
        CaptureSource {
            mut frozen,
            parts,
            read,
            attempt,
        }: CaptureSource,
        corner_card: bool,
        skip_hidden_scan: bool,
    ) {
        let confirmed = Instant::now();
        let save_as = output == CaptureOutput::SaveAs;
        // Taken first: a return below must not leave them set for the next capture.
        let pin = self.pin_delivery.take();
        let (instant, ticket) = match self.instant_delivery.take() {
            Some(request) => (Some(request.kind()), request.ticket),
            None => (None, snip_output::ClipTicket::now()),
        };
        // A fast confirmation can beat the worker. Wait only where the
        // pointer-free pixels can still change this screenshot.
        if frozen.clean_pending() {
            let settled = frozen.settle_for_output(region.bounds());
            for (index, note) in frozen.notes().iter().enumerate() {
                let clean = note.clean;
                if settled.contains(&note.monitor) {
                    info!(
                        monitor = index,
                        method = ?note.method,
                        clean_ms = clean.ms(),
                        replaced = clean.ms().is_some(),
                        waited_ms = ms_since(confirmed),
                        "capture: confirmed before the pointer-free picture; waited for it"
                    );
                }
            }
        }
        if frozen.pointer_draw_failed() {
            warn!("capture: could not draw the frozen pointer, kept the monitor's first picture");
        }
        // An earlier capture still on the graphics card goes out first (two captures within
        // a frame or two).
        self.poll_reading(true);
        // The last capture's breakdown, if its windows never showed.
        if let Some(d) = self.waiting.timing.take() {
            d.log();
        }
        // With a drawing, it is painted in on the graphics card and read back once; if that
        // fails, the picture is read back and the drawing painted in after (`with_drawing`,
        // which decides what goes out when that fails too).
        let flattened = match (&drawing, &self.overlay) {
            (Some(doc), Some(overlay)) => {
                let started = Instant::now();
                let objects = doc.objects().count();
                match start_flatten_frozen(&overlay.renderer(), &frozen, doc, &region) {
                    Ok(work) => Some((work, objects, started)),
                    Err(e) => {
                        warn!("capture: cannot paint the drawing in on the graphics card: {e}");
                        None
                    }
                }
            }
            _ => None,
        };
        let (mut coming, drawing) = match flattened {
            Some((work, objects, started)) => (
                Coming::Flattened {
                    work,
                    objects,
                    started,
                },
                None,
            ),
            None => {
                let read = match read {
                    // The one asked for as the overlay closed failed: the frozen picture is
                    // still here, so it is asked for once more.
                    Some(Err(e)) => {
                        warn!("capture: cannot read the selection back, trying again: {e}");
                        start_read(&frozen, &region)
                    }
                    Some(read) => read,
                    None => start_read(&frozen, &region),
                };
                match read {
                    Ok(r) => (Coming::Read(r), drawing),
                    Err(e) => {
                        error!("capture: cannot read the selection back: {e}");
                        let id = self.next_capture;
                        self.next_capture += 1;
                        self.unread(id, region.bounds(), save_as, pin);
                        return;
                    }
                }
            }
        };
        // The GPU copies above precede any subsequent freeze on this
        // device. A pin owns its own display lifetime, so leave it out.
        if pin.is_none() {
            self.keep_pictures(frozen.into_pictures());
        } else {
            drop(frozen);
        }
        // A plain selection on its way to the clipboard: the clipboard's block is written
        // straight from the read back, ahead of the picture. A freeform's block is cut to its
        // shape there as its picture is (transparent outside), so the clipboard gets the bytes
        // a copy of the finished picture would place.
        // A small one is copied on this thread at once, with nothing to wake or tap.
        let clip = match &mut coming {
            Coming::Read(rb)
                if rb.off_thread()
                    && drawing.is_none()
                    && pin.is_none()
                    && output != CaptureOutput::PngFile =>
            {
                let slot = Arc::new(Mutex::new(None));
                rb.tap(Box::new(ClipTap {
                    block: None,
                    slot: Arc::clone(&slot),
                    wake: self.mailbox.waker(),
                }));
                Some(ClipFeed {
                    slot,
                    handed: None,
                    answer: None,
                })
            }
            _ => None,
        };
        // The loop sleeps while the copy thread copies, until it is done (`App::run`).
        if let Coming::Read(rb) = &mut coming
            && rb.off_thread()
        {
            rb.wake_with(self.mailbox.waker());
        }
        let id = self.next_capture;
        self.next_capture += 1;
        info!(
            run = run_token(),
            attempt,
            capture = id,
            save_as,
            pinned = pin.is_some(),
            "capture delivery"
        );
        self.stage = Stage::Reading(id);
        self.waiting.picture_attempt = attempt;
        self.waiting.timing = Some(Delivery {
            capture: id,
            confirmed,
            read_ms: None,
            copy_ms: None,
            toast: None,
            toast_steps: None,
            card: None,
            over_fade: false,
        });
        EndBlock::protect_until_refresh();
        self.reading = Some(Reading {
            parts,
            id,
            coming,
            bounds: region.bounds(),
            drawing: drawing.map(|d| (d, region)),
            output,
            corner_card,
            skip_hidden_scan,
            started: confirmed,
            pin,
            instant,
            ticket,
            clip,
        });
        // With the graphics card idle (PrtScn, no overlay) the copy may be done already.
        self.poll_reading(false);
    }

    /// Takes the picture being read back once the graphics card has copied it, without
    /// waiting; with `wait`, or past [`READ_LIMIT`], waits for it.
    pub(super) fn poll_reading(&mut self, wait: bool) {
        self.feed_clipboard();
        let Some(r) = self.reading.as_mut() else {
            return;
        };
        let result: Result<Option<Picture>, String> = match &mut r.coming {
            Coming::Flattened {
                work,
                objects,
                started,
            } => {
                let block = wait || r.started.elapsed() >= READ_LIMIT;
                let taken = if block { work.wait() } else { work.poll() };
                match taken {
                    Ok(Some(bitmap)) => {
                        info!(
                            objects = *objects,
                            ms = ms_since(*started),
                            "capture: drawing flattened"
                        );
                        let all_black = snip_capture::is_all_black(&bitmap);
                        Ok(Some(Picture { bitmap, all_black }))
                    }
                    Ok(None) => Ok(None),
                    Err(e) => Err(e.to_string()),
                }
            }
            Coming::Read(rb) if wait || r.started.elapsed() >= READ_LIMIT => {
                rb.wait().map(Some).map_err(|e| e.to_string())
            }
            Coming::Read(rb) => rb.poll().map_err(|e| e.to_string()),
        };
        #[cfg(test)]
        let result = if self.fail_read {
            Err("failed for the test".to_owned())
        } else {
            result
        };
        match result {
            Ok(None) => {}
            Ok(Some(picture)) => {
                // Written with the picture, on this turn: it still goes first.
                self.feed_clipboard();
                if let Some(r) = self.reading.take() {
                    self.on_read(r, picture);
                }
            }
            Err(e) => {
                error!("capture: cannot read the selection back: {e}");
                let Some(r) = self.reading.take() else {
                    return;
                };
                let handed = r.clip.as_ref().is_some_and(|f| f.handed.is_some());
                self.stage = self.stage.read_failed(handed);
                if handed {
                    // Hand-off does not imply placement. Only the owner's reply
                    // can report success, even if it arrives after this failure.
                    error!("capture: no PNG or save after readback failure");
                    self.unread_handed(&r);
                } else {
                    self.unread(r.id, r.bounds, r.output == CaptureOutput::SaveAs, r.pin);
                }
                self.waiting.timing = None;
            }
        }
    }

    /// Hands the clipboard's block of the capture being read back to the clipboard, once the
    /// copy has written it ([`ClipFeed`]); the picture for its PNG follows in `on_read`.
    fn feed_clipboard(&mut self) {
        let Some(r) = self.reading.as_mut() else {
            return;
        };
        let Some(feed) = r.clip.as_mut().filter(|f| f.handed.is_none()) else {
            return;
        };
        let Some(block) = feed
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let (id, ticket) = (r.id, r.ticket);
        let (picture, later) = snip_output::picture_channel();
        let png = (self.copy_image)(
            CaptureImage::Dib(block, later),
            ticket,
            CopyReply {
                capture: id,
                mailbox: self.mailbox.clone(),
            },
        );
        let due = Rc::new(RefCell::new(Some(picture)));
        DUE_PICTURE.set(Rc::downgrade(&due));
        feed.handed = Some((due, png));
        self.stage = self.stage.read(id);
        if let Some(d) = self.waiting.timing.as_mut().filter(|d| d.capture == id) {
            d.read_ms = Some(ms_since(d.confirmed));
        }
    }

    /// Capture `r` had a drawing that could not be painted in: nothing reaches the
    /// clipboard or a file. It ends as a failed copy does (no sound, no toast, the card's "Couldn't copy that image."), the card showing the picture with
    /// what the drawing hid covered.
    fn withhold(&mut self, r: &Reading, plain: Bitmap, error: WinError, black: bool) {
        let id = r.id;
        let card = match &r.drawing {
            Some((doc, _)) => masked(
                plain,
                doc,
                Point {
                    x: r.bounds.left,
                    y: r.bounds.top,
                },
            ),
            None => plain,
        };
        if let Some(pin) = r.pin {
            self.withhold_pin(r, pin, card, &error, black);
            return;
        }
        if let Some(d) = self.waiting.timing.as_mut().filter(|d| d.capture == id) {
            d.read_ms = Some(ms_since(d.confirmed));
        }
        self.stage = self.stage.read(id);
        self.waiting.toast = None;
        // A card still leaving over the overlay plays its leave to the end.
        self.preview = Preview::rest(self.take_preview());
        self.replace_last(LastCapture::new(
            id,
            Arc::new(card),
            black,
            false,
            r.corner_card,
        ));
        self.show_preview();
        self.on_copied(
            id,
            Err(snip_output::ClipError::Win(error)),
            Instant::now(),
            Default::default(),
        );
        if r.output == CaptureOutput::PngFile {
            self.waiting.toast = Some((r.bounds, copy_failed_toast()));
        }
        self.forget_finished_capture();
    }

    /// A pin copies nothing, so only a missed automatic save is an error. Its picture with
    /// what the drawing hid covered is offered then, or once the pin itself is gone.
    fn withhold_pin(
        &mut self,
        r: &Reading,
        pin: PinId,
        masked: Bitmap,
        error: &WinError,
        black: bool,
    ) {
        self.stage = self.stage.read_failed(false);
        self.waiting.timing = None;
        self.pin_png_failed(pin);
        let auto_save = self.settings.screenshots.auto_save;
        let mut last = LastCapture::new(r.id, Arc::new(masked), black, auto_save, true);
        last.warning_area = Some(r.bounds);
        last.save_failed = Some((SaveFailure::Other, error.to_string()));
        if auto_save || self.pins.hwnd(pin).is_none() {
            self.recover(last);
        } else {
            self.waiting.recovery.masked.push((pin, last));
        }
    }

    /// Delivers the finished picture. For a clipboard copy, the toast and corner card
    /// wait for the clipboard's answer while the file can be saved independently.
    fn on_read(&mut self, mut r: Reading, picture: Picture) {
        let Picture {
            bitmap,
            all_black: black,
        } = picture;
        let bitmap = match &r.drawing {
            Some((doc, region)) => match self.with_drawing(bitmap, doc, region, r.bounds) {
                DrawingOutcome::Deliver(b) => b,
                DrawingOutcome::Withhold { plain, error } => {
                    self.withhold(&r, plain, error, black);
                    return;
                }
            },
            None => bitmap,
        };
        if let Some(d) = self.waiting.timing.as_mut().filter(|d| d.capture == r.id) {
            // Set already when the clipboard's block went first.
            d.read_ms.get_or_insert_with(|| ms_since(d.confirmed));
        }
        if let Some(pin) = r.pin {
            self.on_pin_read(&r, pin, bitmap);
            return;
        }
        if black && !r.corner_card {
            warn!("capture: the picture is all black (protected content?)");
        }
        let id = r.id;
        let bitmap = Arc::new(bitmap);
        self.stage = self.stage.read(id);
        let handed = r.clip.as_mut().and_then(|f| f.handed.take());
        let answered = r.clip.as_ref().and_then(|f| f.answer);
        let clip_png = match handed {
            // The clipboard has its block already: the picture is for its PNG.
            Some((due, png)) => {
                if let Some(picture) = due.borrow_mut().take() {
                    picture.send(Arc::clone(&bitmap));
                }
                png
            }
            None if r.output == CaptureOutput::PngFile => {
                let mailbox = self.mailbox.clone();
                let area = r.bounds;
                self.png_copies.copy(
                    Arc::clone(&bitmap),
                    r.ticket,
                    Box::new(move |result| {
                        let at = Instant::now();
                        mailbox.send(Event::Call(Box::new(move |app| {
                            let failed = matches!(CopyEnd::from(&result), CopyEnd::Failed)
                                && app.stage == Stage::Copying(id);
                            app.on_copied(id, result, at, Default::default());
                            if failed {
                                app.waiting.toast = Some((area, copy_failed_toast()));
                            }
                        })));
                    }),
                );
                Default::default()
            }
            None => (self.copy_image)(
                CaptureImage::Bitmap(Arc::clone(&bitmap)),
                r.ticket,
                CopyReply {
                    capture: id,
                    mailbox: self.mailbox.clone(),
                },
            ),
        };
        // The clipboard thread can work during the exit. Start the fade before any file
        // or window queries, which may take much longer.
        let copied_before_exit = self.overlay.as_mut().is_some_and(Overlay::finish_copy_exit);
        // Where an auto-save goes, known before the toast says whether it saves.
        let plan = file_plan(
            r.output == CaptureOutput::SaveAs,
            self.settings.screenshots.auto_save,
            || self.screenshots_folder(),
        );
        let auto_save = matches!(plan, FilePlan::AutoInto(_) | FilePlan::Cannot(_));
        // The toast shows once the copy has answered, over the overlay's exit fade if it
        // still runs (`show_waiting`); `on_copied` drops it if it is not wanted.
        let toast = capture_toast(r.instant, r.output, matches!(plan, FilePlan::AutoInto(_)));
        self.waiting.toast = Some((r.bounds, toast));
        // The reply can already be in the queue after the exit work. Prepare the hidden
        // toast before draining it, as show_waiting does while a later reply is on its way.
        if copied_before_exit {
            self.stage_toast();
        }
        // After an overlay the old card goes (one still leaving over it plays its leave to
        // the end); PrtScn's and Alt+PrtScn's leave it for the new card to take its place
        // ([`App::show_card`]): a click on it meanwhile is for the old capture, which
        // `on_preview` ignores.
        if r.instant.is_none() {
            self.preview = Preview::rest(self.take_preview());
        }
        let format = self.settings.screenshots.format;
        let mut last = LastCapture::new(id, Arc::clone(&bitmap), black, auto_save, r.corner_card);
        last.parts = r.parts.clone();
        last.warning_area = Some(r.bounds);
        // A saved PNG file stands for the kept capture: the clipboard's PNG (4 to 10 MB at
        // 4K) is held only when no such file is coming.
        let png_file = matches!(plan, FilePlan::AutoInto(_)) && format == ImageFormat::Png;
        if self.notifier.is_some() && !png_file {
            last.clip_png = Some(clip_png);
        }
        // The clipboard answered before the picture was in: as `on_copied` does then.
        if let Some((copy, at)) = answered {
            last.copy = copy;
            last.copied_at = Some(at);
            if !toast_wanted(copy, &self.settings.screenshots) {
                self.waiting.toast = None;
            }
        }
        self.replace_last(last);
        let ask_where = matches!(plan, FilePlan::AskWhere);
        match plan {
            FilePlan::Nothing | FilePlan::AskWhere => {}
            FilePlan::AutoInto(folder) => {
                let name = file_name(Kind::Screenshot, local_now(), extension(format));
                self.queue_save(id, SaveTarget::Auto { folder, name }, format);
            }
            FilePlan::Cannot(reason) => {
                warn!("capture: not saved, no destination");
                if let Some(last) = &mut self.last {
                    last.save_failed = Some((SaveFailure::FolderMissing, reason));
                }
            }
        }
        // Once the copy and any auto-save are under way, so neither waits for window enumeration.
        // Skip when the overlay's background monitor scan already confirmed no capture-hiding
        // windows on the desktop.
        if !r.skip_hidden_scan
            && let Some(last) = self.last.as_mut().filter(|l| l.id == id)
        {
            last.hidden = hidden_from_capture(r.bounds);
        }
        if ask_where && let Some((path, format)) = self.choose_save_path(0) {
            self.queue_save(id, SaveTarget::Exact(Replacement::checked(path)), format);
        }
        self.show_preview();
        if answered.is_some() && self.closed.iter().any(|c| c.id == id) {
            self.waiting.toast = self.closed_done(id);
        }
        self.forget_finished_capture();
    }

    /// The clipboard's thread placed the picture of `capture` at `at`, or could not: the
    /// sound plays, and the toast and the card may show.
    pub(super) fn on_copied(
        &mut self,
        capture: u64,
        result: Result<(), snip_output::ClipError>,
        at: Instant,
        steps: snip_output::PlaceSteps,
    ) {
        let copy = CopyEnd::from(&result);
        let stale = !self.waiting.answer_picture(
            &mut self.stage,
            capture,
            copy == CopyEnd::Copied,
            self.overlay.as_ref().and_then(Overlay::fading_attempt),
            || {
                if let Some(o) = &mut self.overlay {
                    o.hand_back_now();
                }
            },
        );
        let size = self
            .last
            .as_ref()
            .filter(|l| l.id == capture)
            .map(|l| l.bitmap.size)
            .or_else(|| {
                self.reading
                    .as_ref()
                    .filter(|r| r.id == capture)
                    .map(|r| r.bounds.size())
            });
        let timing = self
            .waiting
            .timing
            .as_mut()
            .filter(|d| !stale && d.capture == capture);
        // From the confirmation to the bitmap placed, on the clipboard's thread.
        let on_clipboard_ms = timing
            .as_ref()
            .map(|d| at.saturating_duration_since(d.confirmed).as_secs_f64() * 1000.0);
        if let Some(d) = timing {
            d.copy_ms = on_clipboard_ms.zip(d.read_ms).map(|(all, read)| all - read);
        }
        if let Err(e) = result {
            let (stage, code) = match e {
                snip_output::ClipError::Busy => ("open", None),
                snip_output::ClipError::Newer => ("newer copy", None),
                snip_output::ClipError::Unknown => ("no answer in time", None),
                snip_output::ClipError::Win(error) => (error.context, Some(error.code)),
            };
            warn!(
                capture,
                stale,
                stage,
                code,
                ms = on_clipboard_ms,
                open_retries = steps.open_retries,
                dib_placed = steps.dib_placed,
                "capture: not copied"
            );
        } else {
            info!(
                capture,
                stale,
                ms = on_clipboard_ms,
                w = size.map(|s| s.w),
                h = size.map(|s| s.h),
                wait_ms = steps.wait_ms,
                dib_placed = steps.dib_placed,
                started_owner = steps.started_owner,
                open_ms = steps.open_ms,
                open_retries = steps.open_retries,
                empty_ms = steps.empty_ms,
                other_owner = steps.other_owner,
                set_ms = steps.set_ms,
                close_ms = steps.close_ms,
                png_ms = steps.png_ms,
                "capture: on the clipboard"
            );
        }
        let closed = self.closed.iter_mut().find(|c| c.id == capture);
        let closed = closed.map(|c| c.copy = Some(copy)).is_some();
        if stale {
            if let Some((area, says)) = self.closed_done(capture) {
                self.show_toast(area, says);
            }
            return;
        }
        self.waiting.retry_delivery();
        if sound_wanted(copy, &self.settings.screenshots) {
            crate::sound::play_capture_sound();
        }
        if closed {
            // Said whatever `copied_toast` is: the user did not press Copy.
            self.waiting.toast = self.closed_done(capture);
        } else if !toast_wanted(copy, &self.settings.screenshots) {
            self.waiting.toast = None;
        }
        if let Some(last) = self.last.as_mut().filter(|l| l.id == capture) {
            last.copy = copy;
            last.copied_at = Some(at);
        } else if let Some(feed) = self
            .reading
            .as_mut()
            .filter(|r| r.id == capture)
            .and_then(|r| r.clip.as_mut())
        {
            // Its block went ahead of the picture, which is not in yet (`on_read` takes it).
            feed.answer = Some((copy, at));
        }
    }

    /// What `capture` says, if it was finished because its overlay was closed and what
    /// became of it is known now; once. Its picture may still be on its way, and with it its
    /// save.
    fn closed_done(&mut self, capture: u64) -> Option<(Rect, ToastSays)> {
        if self.reading.as_ref().is_some_and(|r| r.id == capture) {
            return None;
        }
        let i = self.closed.iter().position(|c| c.id == capture)?;
        let c = self.closed.get(i).filter(|c| !c.saving)?;
        let copy = c.copy?;
        let says = match c.unread {
            Some(to_save) => unread_says(copy, to_save),
            None => closed_says(copy, c.saved),
        };
        let area = c.area;
        // A copy-only close message must not replace the only warning that
        // this write failed. The warning can wait through a lock or another toast.
        let warning = self
            .waiting
            .recovery
            .get(capture)
            .is_some_and(|f| f.warning.is_some());
        let says = says.filter(|_| !(warning && copy == CopyEnd::Copied));
        self.closed.remove(i);
        // As for every capture, its "copied" shows only with `copied_toast` on.
        says.filter(|s| *s != ToastSays::Copied || self.settings.screenshots.copied_toast)
            .map(|says| (area, says))
    }

    /// The picture of `capture` cannot be read, so it is neither copied nor saved: said on the
    /// monitor of `area`, whatever `copied_toast` is. A pin shows its picture already: only
    /// its automatic save is missed.
    fn unread(&mut self, capture: u64, area: Rect, save_as: bool, pin: Option<PinId>) {
        if let Some(pin) = pin {
            self.pin_png_failed(pin);
        }
        if let Some(i) = self.closed.iter().position(|c| c.id == capture) {
            let area = self.closed.remove(i).area;
            if let Some(says) = closed_says(CopyEnd::Failed, false) {
                self.show_toast(area, says);
            }
        } else if !(save_as || pin.is_some()) {
            self.waiting.toast = Some((area, copy_failed_toast()));
        } else if save_as || self.settings.screenshots.auto_save {
            self.waiting.toast = unread_says(CopyEnd::Copied, true).map(|says| (area, says));
        }
    }

    /// The picture of `r` cannot be read, but the clipboard was given its block: its answer
    /// tells what became of it ([`App::closed_done`]), now if it came already.
    fn unread_handed(&mut self, r: &Reading) {
        let to_save = r.output == CaptureOutput::SaveAs || self.settings.screenshots.auto_save;
        let answer = r.clip.as_ref().and_then(|f| f.answer);
        let i = self.closed.iter().position(|c| c.id == r.id);
        let mut capture = match i {
            Some(i) => self.closed.remove(i),
            None => ClosedCapture {
                unread: Some(to_save),
                ..ClosedCapture::new(r.id, r.bounds)
            },
        };
        if let Some((copy, _)) = answer {
            capture.copy = Some(copy);
        }
        self.closed.push(capture);
        if answer.is_some() {
            self.waiting.toast = self.closed_done(r.id);
        }
    }

    pub(super) fn screenshots_folder(&self) -> Result<PathBuf, String> {
        let configured = &self.settings.screenshots.folder;
        if configured.is_empty() {
            snip_win::screenshots_folder()
                .map_err(|e| format!("the Screenshots folder is unknown ({e})"))
        } else {
            Ok(PathBuf::from(configured))
        }
    }

    /// The save worker can finish after the next copy.
    fn replace_last(&mut self, last: LastCapture) {
        if let Some(mut old) = self.last.replace(last)
            && old.saving
        {
            old.preview_open = false;
            self.waiting.earlier.push(old);
        }
    }

    pub(super) fn capture_mut(&mut self, id: u64) -> Option<&mut LastCapture> {
        self.last
            .iter_mut()
            .chain(&mut self.waiting.earlier)
            .find(|c| c.id == id)
    }

    /// Saves a capture from its card or notification to `target`.
    pub(super) fn queue_save(&mut self, capture: u64, target: SaveTarget, format: ImageFormat) {
        let picture = if let Some(f) = self.waiting.recovery.get_mut(capture) {
            // A previous attempt may already have used its warning.
            f.source.warning_area.get_or_insert_default();
            f.saving = true;
            f.dismissible = false;
            f.auto_save = false;
            SavePicture::notification(&f.source, format)
        } else if let Some(last) = self.capture_mut(capture) {
            SavePicture::Encode(Arc::clone(&last.bitmap), format)
        } else {
            return;
        };
        let sent = self.send_save(SaveJob {
            capture,
            picture,
            target,
            pin: None,
        });
        if let Some(c) = self.closed.iter_mut().find(|c| c.id == capture) {
            c.saving = sent;
        }
        if !sent {
            warn!(capture, stage = "queue", "capture: not saved");
        }
        if let Some(last) = self.capture_mut(capture) {
            last.saving = sent;
            if !sent {
                last.save_failed =
                    Some((SaveFailure::Other, "the saving thread cannot start".into()));
            }
        } else if !sent && let Some(f) = self.waiting.recovery.get_mut(capture) {
            f.saving = false;
            f.note = PreviewNote::SaveFailed {
                kind: SaveFailure::Other,
                reason: "the saving thread cannot start".into(),
            };
            f.offer = Offer::Waiting;
        }
    }

    /// Hands `job` to the saving thread, started for the first one. Whether it took it.
    pub(super) fn send_save(&mut self, job: SaveJob) -> bool {
        EndBlock::cancel_retry();
        SaveWorker::send(&mut self.saver, job, || {
            SaveWorker::start(self.mailbox.clone())
        })
    }

    pub(super) fn new_attempt(&mut self, id: u64) {
        if let Some(f) = self.waiting.recovery.get_mut(id) {
            f.dismissible = false;
        }
    }

    /// Before failure only an unchanged original can stand in for the pending write.
    pub(super) fn resolve_capture(&mut self, id: u64, at: Instant, original: Option<PathBuf>) {
        let failure = self.waiting.recovery.get(id);
        if original.is_some() || failure.is_some_and(|f| at >= f.since) {
            self.finish_recovery(id);
        }
        let Some(path) = original else { return };
        self.pins.saved_name(id, &path);
        for (_, pin) in &mut self.pin_saves {
            if pin.id == id {
                pin.saved = Some(path.clone());
            }
        }
        if let Some(last) = self.capture_mut(id).filter(|c| c.saving) {
            last.saved = Some(path.clone());
            if let Some(k) = self.kept.get_mut(id) {
                k.saved = Some(path);
            }
        }
    }

    fn tell_editors_saved(&self, id: u64, path: &Path) {
        for e in self.editors.iter().filter(|e| e.capture_id() == Some(id)) {
            e.file_saved(path.to_owned());
        }
    }

    pub(super) fn on_saved(&mut self, capture: u64, outcome: SaveOutcome) {
        EndBlock::cancel_retry();
        if let SaveOutcome::Saved(path) = &outcome {
            self.pins.saved_name(capture, path);
        }
        if let Some(f) = self.waiting.recovery.get_mut(capture).filter(|f| f.saving) {
            f.saving = false;
            match outcome {
                SaveOutcome::Saved(path) => {
                    self.finish_recovery(capture);
                    self.tell_editors_saved(capture, &path);
                }
                SaveOutcome::NeedsOtherFolder { reason, kind, .. } => {
                    f.note = PreviewNote::SaveFailed { reason, kind };
                    if !f.local && !self.settings.screenshots.preview_errors {
                        f.warning = Some(Warning::Ready);
                    }
                }
            }
            return;
        }
        if capture & PIN_SAVE != 0 {
            self.on_pin_saved(capture, outcome);
            return;
        }
        if let Some(c) = self.closed.iter_mut().find(|c| c.id == capture) {
            (c.saving, c.saved) = (false, matches!(outcome, SaveOutcome::Saved(_)));
        }
        self.capture_saved(capture, outcome);
        // A close status can still be due after the last preview has gone.
        if let Some((area, says)) = self.closed_done(capture) {
            self.show_toast(area, says);
        }
    }

    fn capture_saved(&mut self, capture: u64, outcome: SaveOutcome) {
        if let (SaveOutcome::Saved(path), Some(kept)) = (&outcome, self.kept.get_mut(capture)) {
            kept.saved = Some(path.clone());
        }
        let Some(last) = self.capture_mut(capture) else {
            return;
        };
        last.saving = false;
        match outcome {
            SaveOutcome::Saved(path) => {
                info!("capture: saved");
                last.saved = Some(path.clone());
                last.save_failed = None;
                // A slow Save as can finish after a newer capture. Only the current
                // one still wants its success preview. Failures always reach recovery.
                if !last.auto_save
                    && matches!(self.stage, Stage::Copying(id) | Stage::Answered(id, _) if id == capture)
                {
                    self.waiting.card = true;
                }
                self.tell_editors_saved(capture, &path);
                // A lock can keep an unwanted preview waiting indefinitely.
                // Until the clipboard answers it could still need an error card.
                if self.away()
                    && self.waiting.card
                    && !matches!(self.stage, Stage::Copying(id) if id == capture)
                    && let Some(last) = self.last.as_ref().filter(|l| l.id == capture)
                    && !preview_wanted(&last.note(), &self.settings.screenshots)
                {
                    self.waiting.card = false;
                }
            }
            // A user save of the unchanged original can beat this answer.
            SaveOutcome::NeedsOtherFolder { .. } if last.saved.is_some() => {}
            SaveOutcome::NeedsOtherFolder { reason, kind, .. } => {
                last.save_failed = Some((kind, reason));
                if let Some(i) = self.waiting.earlier.iter().position(|c| c.id == capture) {
                    let earlier = self.waiting.earlier.remove(i);
                    self.recover(earlier);
                } else {
                    self.show_preview();
                }
            }
        }
        self.forget_finished_capture();
    }

    /// Has the corner card of the last capture show on a later turn of the loop, once the
    /// copy has answered and the overlay does not need the UI thread (`show_waiting`). A
    /// card still showing then gives it its place: "Save elsewhere"
    /// coming to a capture's card does not enter again, nor does PrtScn's. A capture through
    /// the overlay drops the card before this (`on_read`, `withhold`), one still leaving
    /// over the overlay once its leave ends.
    pub(super) fn show_preview(&mut self) {
        if let Some(last) = self.last.take_if(|last| last.save_failed.is_some()) {
            // A refused job or an early failure can still correct a pending toast.
            if let Some((_, says)) = &mut self.waiting.toast {
                *says = match *says {
                    ToastSays::CopiedAndSaved => ToastSays::Copied,
                    ToastSays::WindowCopiedAndSaved => ToastSays::WindowCopied,
                    other => other,
                };
            }
            self.waiting.card = false;
            if last.preview_open {
                self.preview = Preview::rest(self.take_preview());
            }
            self.recover(last);
            return;
        }
        // Save as gets a single final preview. Its copy toast need not wait.
        self.waiting.card = !self.last.as_ref().is_some_and(|l| l.saving && !l.auto_save);
    }

    /// Lets go of the last picture once its preview is gone (and none waits to show) and
    /// nothing saves it.
    pub(super) fn forget_finished_capture(&mut self) {
        self.waiting.earlier.retain(|c| c.saving);
        if !self.waiting.card
            && self
                .last
                .as_ref()
                .is_some_and(|l| !l.saving && !l.preview_open)
        {
            self.last = None;
        }
    }
}
