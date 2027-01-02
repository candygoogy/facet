//! The save worker, PNG copies and the files themselves, off the message thread.

use super::*;

pub(super) fn save_as_format(settings: &Screenshots) -> ImageFormat {
    if settings.auto_save {
        settings.format
    } else {
        ImageFormat::Png
    }
}

pub(crate) fn save_as_name(format: ImageFormat, file: Option<&Path>, framed: bool) -> String {
    let ext = extension(format);
    let suffix = if framed { " - framed" } else { "" };
    if let Some(stem) = file.and_then(Path::file_stem) {
        return format!("{}{suffix}.{ext}", stem.to_string_lossy());
    }
    let mut name = file_name(Kind::Screenshot, local_now(), ext);
    if framed {
        name.insert_str(name.len() - ext.len() - 1, suffix);
    }
    name
}

/// Where a picture is saved.
pub(super) enum SaveTarget {
    /// In `folder`, under `name` or the first free numbered form of it.
    Auto { folder: PathBuf, name: String },
    /// Exactly here, replacing a file (the Save as dialog asked first).
    Exact(Replacement),
}

pub(super) struct SaveJob {
    pub(super) capture: u64,
    pub(super) picture: SavePicture,
    pub(super) target: SaveTarget,
    /// A pinned capture's pin, saved as PNG: it takes the file's bytes as its own PNG as
    /// soon as they are encoded, before the file is written, instead of encoding the same
    /// picture again ([`App::pin_png_made`]).
    pub(super) pin: Option<PinId>,
}

pub(super) enum SavePicture {
    /// An older notification may still be compressing or need a PNG decoded.
    Notification(crate::notify::Picture, ImageFormat),
    Encode(Arc<Bitmap>, ImageFormat),
    /// A pin already has a file-quality PNG. Only JPEG needs decoding.
    Pin(Arc<Vec<u8>>, ImageFormat),
}

impl SavePicture {
    pub(super) fn notification(kept: &Kept, format: ImageFormat) -> Self {
        Self::Notification(kept.picture(), format)
    }

    pub(super) fn format(&self) -> ImageFormat {
        match self {
            Self::Notification(_, f) | Self::Encode(_, f) | Self::Pin(_, f) => *f,
        }
    }
}

/// How many jobs of one kind are still in progress.
#[derive(Default)]
pub(super) struct UnderWay {
    count: Mutex<usize>,
    none_left: Condvar,
}

impl UnderWay {
    pub(super) fn busy(&self) -> bool {
        self.count.try_lock().map_or(true, |n| *n != 0)
    }

    fn change(&self, by: impl FnOnce(usize) -> usize) {
        let mut count = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        *count = by(*count);
        if *count == 0 {
            self.none_left.notify_all();
        }
    }

    /// Waits until none is left, at most `limit`. How many are.
    pub(super) fn wait(&self, limit: Duration) -> usize {
        let count = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        let (count, _) = self
            .none_left
            .wait_timeout_while(count, limit, |count| *count > 0)
            .unwrap_or_else(PoisonError::into_inner);
        *count
    }
}

/// A save or a picture on its way to a window. An update must wait for either.
pub(crate) struct CountedWork(Arc<UnderWay>);

impl CountedWork {
    pub(crate) fn save() -> Self {
        EndBlock::protect_until_refresh();
        SAVES.with(Self::start)
    }

    pub(crate) fn picture() -> Self {
        PICTURES.with(Self::start)
    }

    pub(crate) fn open_with() -> Self {
        OPEN_WITH.with(Self::start)
    }

    fn start(work: &Arc<UnderWay>) -> Self {
        work.change(|n| n + 1);
        Self(Arc::clone(work))
    }
}

impl Drop for CountedWork {
    fn drop(&mut self) {
        self.0.change(|n| n.saturating_sub(1));
    }
}

/// Copy as a file has one encoder shared by the capture screen and every editor.
/// No thread until the first request. The file is the only clipboard format and
/// always has its own name, independent of any editable or auto-saved file.
pub(crate) struct PngCopies {
    pub(super) folder: PathBuf,
    pub(super) place: Arc<PlacePng>,
    worker: RefCell<Option<PngWorker>>,
}

type PlacePng =
    dyn Fn(&[PathBuf], snip_output::ClipTicket) -> Result<(), snip_output::ClipError> + Send + Sync;

struct PngWorker {
    jobs: Sender<PngJob>,
    thread: JoinHandle<()>,
}

struct PngJob {
    name: Option<Arc<str>>,
    picture: SaveInput,
    ticket: snip_output::ClipTicket,
    done: CopyDone,
    // Updates and the bounded sign-out wait account for this file until
    // the clipboard owner answers, even if its editor has been closed.
    _work: CountedWork,
}

impl PngCopies {
    pub(super) fn new(data: &Path) -> Self {
        Self {
            folder: snip_ipc::temporary_recordings_folder(data),
            place: Arc::new(snip_output::copy_files_asked),
            worker: RefCell::default(),
        }
    }

    fn start(&self) -> std::io::Result<PngWorker> {
        let (jobs, rx) = mpsc::channel::<PngJob>();
        let folder = self.folder.clone();
        let place = Arc::clone(&self.place);
        let thread = std::thread::Builder::new()
            .name("facet-copy-png".into())
            .spawn(move || {
                for job in rx {
                    let result = place_png(
                        &folder,
                        job.name.as_deref(),
                        job.picture,
                        job.ticket,
                        &*place,
                    );
                    (job.done)(result);
                }
            })?;
        Ok(PngWorker { jobs, thread })
    }

    pub(crate) fn copy(
        &self,
        picture: Arc<Bitmap>,
        ticket: snip_output::ClipTicket,
        done: CopyDone,
    ) {
        self.request(None, ticket, done)(SaveInput::Ready(picture));
    }

    /// Reserve the worker and the ticket at the click. The sender keeps
    /// the encoder running through Quit until the picture arrives.
    pub(crate) fn request(
        &self,
        name: Option<Arc<str>>,
        ticket: snip_output::ClipTicket,
        done: CopyDone,
    ) -> impl FnOnce(SaveInput) + Send + 'static + use<> {
        let mut worker = self.worker.borrow_mut();
        if worker
            .as_ref()
            .is_none_or(|running| running.thread.is_finished())
        {
            *worker = self.start().ok();
        }
        let jobs = worker.as_ref().map(|running| running.jobs.clone());
        let work = CountedWork::save();
        move |picture| {
            let Some(jobs) = jobs else {
                done(Err(png_failure("cannot start PNG copy")));
                return;
            };
            let job = PngJob {
                name,
                picture,
                ticket,
                done,
                _work: work,
            };
            if let Err(lost) = jobs.send(job) {
                (lost.0.done)(Err(png_failure("PNG copy worker stopped")));
            }
        }
    }

    /// The clipboard owner must still be running while the last file is placed.
    pub(super) fn finish(&self) {
        if let Some(worker) = self.worker.take() {
            drop(worker.jobs);
            let _ = worker.thread.join();
        }
    }
}

fn png_failure(why: &'static str) -> snip_output::ClipError {
    WinError::new(why, windows::Win32::Foundation::E_FAIL.0).into()
}

/// Pixels for a file copy can arrive after a later copy has already won.
pub(super) fn png_copy_bytes(
    picture: &SaveInput,
    superseded: impl Fn() -> bool,
) -> Result<Vec<u8>, snip_output::ClipError> {
    if superseded() {
        return Err(snip_output::ClipError::Newer);
    }
    let bytes = match picture {
        SaveInput::Ready(pixels) => snip_output::encode::encode_png_fast(pixels, &superseded),
        SaveInput::Rows(rows) => rows.encode_png_fast(&superseded),
        SaveInput::Framed(output) => output
            .pixels()
            .and_then(|b| snip_output::encode::encode_png_fast(&b, &superseded)),
    };
    if superseded() {
        return Err(snip_output::ClipError::Newer);
    }
    bytes.ok_or_else(|| png_failure("cannot encode PNG copy"))
}

pub(super) fn place_png(
    folder: &Path,
    source: Option<&str>,
    picture: SaveInput,
    ticket: snip_output::ClipTicket,
    place: &PlacePng,
) -> Result<(), snip_output::ClipError> {
    let name = crate::sharing::png_name(folder, source);
    let bytes = png_copy_bytes(&picture, || ticket.superseded())?;
    drop(picture);
    let file = snip_output::write_unique_tracked(folder, &name, &bytes)
        .map_err(|_| png_failure("cannot write PNG copy"))?;
    drop(bytes);
    let result = place(std::slice::from_ref(file.path()), ticket);
    // Unknown means the owner may already have published this path. Leave it
    // to the usual sweep, which protects files the clipboard still references.
    if !matches!(result, Ok(()) | Err(snip_output::ClipError::Unknown)) {
        file.remove();
    }
    result
}

pub(super) fn drag_png<E>(
    folder: &Path,
    source: Option<&str>,
    png: &[u8],
    drag: impl FnOnce(&Path) -> Result<bool, E>,
) -> Result<Result<bool, E>, std::io::Error> {
    let name = crate::sharing::png_name(folder, source);
    let file = snip_output::write_unique_tracked(folder, &name, png)?;
    let result = drag(file.path());
    if !matches!(result, Ok(true)) {
        file.remove();
    }
    Ok(result)
}

/// The worker thread that encodes and saves, one picture after the other.
pub(super) struct SaveWorker {
    pub(super) under_way: Arc<UnderWay>,
    pub(super) jobs: Option<Sender<(SaveJob, CountedWork)>>,
    pub(super) thread: Option<JoinHandle<()>>,
}

impl SaveWorker {
    pub(super) fn start(mailbox: Mailbox) -> Option<SaveWorker> {
        Self::start_with(move |event| mailbox.send(event))
    }

    pub(super) fn start_with(post: impl Fn(Event) + Send + 'static) -> Option<SaveWorker> {
        let (tx, rx) = mpsc::channel::<(SaveJob, CountedWork)>();
        let under_way = SAVES.with(Arc::clone);
        let replies = SAVE_REPLIES.with(Arc::clone);
        let thread = std::thread::Builder::new()
            .name("snip-save".into())
            .spawn(move || {
                let mut swept = false;
                for (job, pending) in rx {
                    let started = Instant::now();
                    let format = job.picture.format();
                    // Core's crash handler must know the panic is handled. Report a
                    // normal save failure so the card keeps its picture for a retry.
                    let outcome = snip_win::catch_panic(std::panic::AssertUnwindSafe(|| {
                        save(job.picture, &job.target, job.pin, |pin, png, thumb| {
                            post(Event::Call(Box::new(move |app: &mut App| {
                                app.pin_png_made(pin, png, thumb);
                            })));
                        })
                    }))
                    .unwrap_or_else(|_| {
                        // A pin sharing this encode must not keep an action waiting.
                        // A failure after the PNG arrived leaves those bytes intact.
                        if let Some(pin) = job.pin {
                            post(Event::PinPngFailed(pin));
                        }
                        SaveOutcome::NeedsOtherFolder {
                            reason: "the saving thread could not finish this picture".into(),
                            kind: SaveFailure::Other,
                            stage: snip_output::SaveStage::Queue,
                            code: None,
                        }
                    });
                    log_save(job.capture, &job.target, format, &outcome, started);
                    if let (SaveTarget::Auto { folder, .. }, SaveOutcome::Saved(_), false) =
                        (&job.target, &outcome, swept)
                    {
                        swept = true;
                        sweep_leftover_saves(folder.clone());
                    }
                    post(Event::Saved {
                        capture: job.capture,
                        outcome,
                        _reply: CountedWork::start(&replies),
                    });
                    drop(pending);
                }
            })
            .ok()?;
        Some(SaveWorker {
            under_way,
            jobs: Some(tx),
            thread: Some(thread),
        })
    }

    pub(super) fn send(
        slot: &mut Option<Self>,
        job: SaveJob,
        start: impl FnOnce() -> Option<Self>,
    ) -> bool {
        if slot
            .as_ref()
            .is_none_or(|worker| worker.thread.as_ref().is_some_and(JoinHandle::is_finished))
        {
            *slot = start();
        }
        slot.as_ref().is_some_and(|s| s.queue(job))
    }

    /// Whether the thread took `job`.
    pub(super) fn queue(&self, job: SaveJob) -> bool {
        // A disconnected receiver drops the count along with every unstarted job.
        self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send((job, CountedWork::start(&self.under_way)))
                .is_ok()
        })
    }
}

impl Drop for SaveWorker {
    fn drop(&mut self) {
        // Saves already asked for are finished first.
        self.jobs = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Removes, on a thread of its own, the temporaries that a killed or crashed Facet left in
/// the screenshots folder. After a run's first automatic save: the start pays nothing, and
/// the folder is there.
fn sweep_leftover_saves(folder: PathBuf) {
    let spawned = std::thread::Builder::new()
        .name("snip-sweep".into())
        .spawn(move || {
            // Only a process known to have ended: one that cannot be opened may still run.
            let ended = |pid| snip_win::liveness(pid) == snip_win::Liveness::Ended;
            let removed = snip_output::sweep_leftovers(&folder, &ended);
            if removed > 0 {
                info!(
                    removed,
                    "saves: temporaries left by an ended process removed"
                );
            }
        });
    if let Err(e) = spawned {
        warn!("saves: cannot start the sweep of leftovers: {e}");
    }
}

pub(super) fn log_save(
    capture: u64,
    target: &SaveTarget,
    format: ImageFormat,
    outcome: &SaveOutcome,
    started: Instant,
) {
    let mode = if matches!(target, SaveTarget::Auto { .. }) {
        "auto"
    } else {
        "dialog"
    };
    let ms = ms_since(started);
    match outcome {
        SaveOutcome::Saved(_) => info!(
            capture,
            mode,
            ?format,
            ms,
            ok = true,
            "save worker finished"
        ),
        SaveOutcome::NeedsOtherFolder {
            kind, stage, code, ..
        } => {
            warn!(
                capture,
                mode,
                ?format,
                ms,
                ok = false,
                ?kind,
                ?stage,
                code,
                "save worker finished"
            );
        }
    }
}

/// A pinned capture shares its PNG with the pin before writing the file. A later
/// Save as PNG from the pin already has those bytes.
pub(super) fn save(
    picture: SavePicture,
    target: &SaveTarget,
    pin: Option<PinId>,
    to_pin: impl FnOnce(PinId, Arc<Vec<u8>>, Bitmap),
) -> SaveOutcome {
    let decode_failed = |reason: &str| SaveOutcome::NeedsOtherFolder {
        reason: reason.to_owned(),
        stage: snip_output::SaveStage::Decode,
        code: None,
        kind: SaveFailure::Other,
    };
    // Finish with the worker's source before file I/O. A capture can still
    // need its own reference for Save elsewhere.
    let (bytes, format) = match picture {
        SavePicture::Notification(source, format) => {
            let Some(bitmap) = source.get() else {
                return decode_failed("the notification picture no longer decodes");
            };
            drop(source);
            (
                Arc::new(snip_output::encode_for_file(&bitmap, format)),
                format,
            )
        }
        SavePicture::Encode(bitmap, format) => {
            let bytes = Arc::new(snip_output::encode_for_file(&bitmap, format));
            if let Some(pin) = pin {
                let thumb = snip_output::drag_thumbnail(&bitmap);
                drop(bitmap);
                to_pin(pin, Arc::clone(&bytes), thumb);
            }
            (bytes, format)
        }
        SavePicture::Pin(png, ImageFormat::Png) => (png, ImageFormat::Png),
        SavePicture::Pin(png, ImageFormat::Jpg) => {
            let Some(bitmap) = snip_output::encode::decode_png(&png) else {
                return decode_failed("pin: cannot read its picture back");
            };
            drop(png);
            (
                Arc::new(snip_output::encode_for_file(&bitmap, ImageFormat::Jpg)),
                ImageFormat::Jpg,
            )
        }
    };
    // Save as replaces the file the user chose (its dialog asked); an automatic save never
    // replaces one: it takes the next free name, also when another save is just taking one.
    match target {
        SaveTarget::Auto { folder, name } => {
            snip_output::save_encoded(&bytes, folder, name, format)
        }
        SaveTarget::Exact(request) => request.write(&bytes, format),
    }
}

/// The auto-save of pinned capture `capture`, into `folder` as `name`: a PNG save makes
/// the pin's PNG too ([`SaveJob::pin`]); for a JPEG one the pin encodes its own.
pub(super) fn pinned_save_job(
    capture: u64,
    bitmap: Arc<Bitmap>,
    folder: PathBuf,
    name: String,
    format: ImageFormat,
    pin: PinId,
) -> SaveJob {
    SaveJob {
        capture,
        picture: SavePicture::Encode(bitmap, format),
        target: SaveTarget::Auto { folder, name },
        pin: (format == ImageFormat::Png).then_some(pin),
    }
}
