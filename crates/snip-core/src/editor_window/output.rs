//! The picture out of the editor: pixels, clipboard and files.

use super::*;

/// The problem toast for a failed picture save of `kind`.
pub(crate) fn save_failed_text(kind: snip_win::SaveFailure) -> &'static str {
    if kind == snip_win::SaveFailure::AlreadyExists {
        SAVE_EXISTS
    } else {
        SAVE_FAILED
    }
}

/// A save or copy worker may still be encoding these pixels. Only reuse them
/// for the exact document revision, including its crop. Never keep a picture
/// alive just in case another request follows.
#[derive(Default)]
pub(super) struct SharedOutput {
    pub(super) revision: u64,
    pixels: Weak<Bitmap>,
    rows: Weak<snip_output::save::EditedPicture>,
    pub(super) building: row_copy::Building,
}

/// An immutable snapshot of the edit at the time of a save or copy.
#[derive(Clone)]
pub(crate) enum SaveInput {
    Framed(Arc<frame::Output>),
    Ready(Arc<Bitmap>),
    Rows(Arc<snip_output::save::EditedPicture>),
}

impl SaveInput {
    /// Resolve exactly the revision requested. Share and file consumers
    /// should call this on their worker, after taking the snapshot on the UI.
    pub(crate) fn bitmap(&self) -> Option<Arc<Bitmap>> {
        match self {
            Self::Ready(b) => Some(b.clone()),
            Self::Rows(rows) => rows.bitmap().map(Arc::new),
            Self::Framed(output) => output.pixels(),
        }
    }
}

impl SharedOutput {
    pub(super) fn remember(&mut self, revision: u64, pixels: &Arc<Bitmap>) {
        self.revision = revision;
        self.building = row_copy::Building::default();
        self.pixels = Arc::downgrade(pixels);
        self.rows = Weak::new();
    }

    fn remember_rows(&mut self, revision: u64, rows: &Arc<snip_output::save::EditedPicture>) {
        self.revision = revision;
        self.building = row_copy::Building::default();
        self.pixels = Weak::new();
        self.rows = Arc::downgrade(rows);
    }

    pub(super) fn for_save(&self, revision: u64) -> Option<SaveInput> {
        if self.revision != revision {
            return None;
        }
        self.pixels
            .upgrade()
            .or_else(|| self.building.ready())
            .map(SaveInput::Ready)
            .or_else(|| self.rows.upgrade().map(SaveInput::Rows))
    }

    pub(super) fn get(&mut self, revision: u64) -> Option<Arc<Bitmap>> {
        match self.for_save(revision)? {
            SaveInput::Framed(output) => output.pixels(),
            SaveInput::Ready(pixels) => Some(pixels),
            SaveInput::Rows(rows) => {
                let pixels = Arc::new(rows.bitmap()?);
                self.pixels = Arc::downgrade(&pixels);
                Some(pixels)
            }
        }
    }

    /// Use a read-back that already belongs to this edit. A different edit
    /// leaves the pending copy untouched.
    pub(super) fn finish_read_back(
        &mut self,
        drawing: u64,
        (revision, work): &mut (u64, Flattening),
    ) -> Result<Option<Arc<Bitmap>>, WinError> {
        if *revision != drawing {
            return Ok(None);
        }
        if let Some(pixels) = self.get(drawing) {
            return Ok(Some(pixels));
        }
        let b = work.wait()?.ok_or(WinError::new(
            "editor: missing read-back",
            windows::Win32::Foundation::E_FAIL.0,
        ))?;
        let pixels = Arc::new(b);
        self.remember(drawing, &pixels);
        Ok(Some(pixels))
    }
}

/// Keep the output kind with its revision, even if the user toggles Frame
/// or undoes an edit before the writer answers.
#[derive(Clone, Copy)]
pub(super) struct SaveRevision {
    pub(super) drawing: u64,
    pub(super) original: bool,
    pub(super) framed: bool,
}

/// The workers leave copy, recognition and save results here for the
/// editor to read at its next message.
#[derive(Default)]
pub(super) struct Answers {
    /// Set by worker threads before posting `WM_EDITOR_WAKE`, avoiding mutex locks on
    /// every Win32 message (1-8 kHz `WM_MOUSEMOVE` / `WM_SETCURSOR`) when idle.
    pub(super) pending: AtomicBool,
    /// The ticket of a manual copy (None for automatic) and its result.
    pub(super) list: Mutex<Vec<(Option<ClipTicket>, CopyEnd)>>,
    /// The recognitions finished and not yet read ([`State::text_sink`]).
    texts: Mutex<Vec<Done>>,
    /// A reply can be read after Core learns of an automatic save failure.
    pub(super) saves: Mutex<Vec<(SaveRevision, SaveOutcome, Instant)>>,
}

impl Answers {
    pub(super) fn wake(&self, hwnd: isize) {
        self.pending.store(true, Ordering::Release);
        // SAFETY: posting to a window handle is safe from any thread; a window gone
        // meanwhile only makes the call fail.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(hwnd as *mut core::ffi::c_void)),
                WM_EDITOR_WAKE,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
}

pub(super) enum CopyConfirmation {
    Caption,
    Words,
    Code(ControlId),
    Colour { button: ControlId, colour: [u8; 4] },
}

/// Only explicit Save and Copy can wait for fresh painted strips.
pub(super) enum RowRead {
    Ready,
    Wait,
}

/// Whether a save waits for its file to be written ([`State::save_to`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Saving {
    /// Written before the call returns: a save the close waits on.
    Wait,
    /// Encoded and written on a thread of its own; the answer comes later.
    Background,
}

/// Hands the requested snapshot and its original ticket to the clipboard owner.
/// Tests replace [`copy_image_now`] to check the handoff without a clipboard.
pub(super) type CopyImage = fn(SaveInput, ClipTicket, crate::app::CopyDone);

impl State {
    /// Two requests for the same edit can share the one read-back, even
    /// while one is being written to a file and the other to the clipboard.
    pub(super) fn output_pixels(&mut self) -> Option<Arc<Bitmap>> {
        if self.markup.doc.frame().is_some() {
            return self.frame_input(RowRead::Wait, None)?.bitmap();
        }
        let revision = self.markup.doc.revision();
        #[cfg(test)]
        if self.fail_flatten {
            return self.flattened();
        }
        if self.image.is_some()
            && !self.needs_recovery()
            && let Some(b) = self.shared_output.get(revision)
        {
            return Some(b);
        }
        let b = self.flattened()?;
        if !Arc::ptr_eq(&b, &self.picture) {
            self.shared_output.remember(revision, &b);
        }
        Some(b)
    }

    /// The picture with its drawing, cut to the crop.
    pub(super) fn flattened(&self) -> Option<Arc<Bitmap>> {
        let image = self.image.as_ref()?;
        let out = Region::Rect(self.markup.doc.crop().unwrap_or_else(|| self.full()));
        let started = Instant::now();
        #[cfg(test)]
        if self.fail_flatten {
            warn!("editor: cannot flatten the picture: failed for the test");
            return None;
        }
        if uses_original_pixels(&self.markup.doc) {
            return Some(Arc::clone(&self.picture));
        }
        match flatten_image(
            &self.renderer,
            &self.picture,
            image,
            &self.markup.doc,
            Point { x: 0, y: 0 },
            &out,
        ) {
            Ok(b) => {
                info!(
                    ms = started.elapsed().as_secs_f64() * 1000.0,
                    "editor: flattened"
                );
                Some(Arc::new(b))
            }
            Err(e) => {
                warn!("editor: cannot flatten the picture: {e}");
                None
            }
        }
    }

    pub(super) fn cancel_pending_picture(&mut self) {
        self.saved_copy = None;
        drop(self.take_auto_copy());
    }

    /// Stop the hold and read-back timers. A manual picture can still use
    /// the work. Leave a submitted copy in flight until its answer arrives.
    fn take_auto_copy(&mut self) -> Option<(u64, Flattening)> {
        if self.auto.wanted() {
            self.auto.copied_by_hand();
        }
        let held = self.cancel_held_copy();
        let pending = self.take_copy_back();
        if pending.is_some() || held {
            self.auto.not_copied();
        }
        pending
    }

    pub(super) fn transfer_name(&self) -> Option<Arc<str>> {
        match &self.file {
            Some(path) => crate::sharing::leaf(path),
            None => self.imported_name.clone(),
        }
    }

    /// Both manual commands commit the same flattened crop. Cancel a pending
    /// automatic copy before taking the ticket, even if flattening takes time.
    pub(super) fn copy_by_hand(&mut self, as_file: bool) {
        self.forget_text_reply();
        self.drop_scan();
        // An ordinary copy can go out before the button repaints at the end
        // of this message. Recover first if the device or image was lost.
        if as_file
            || self.image.is_none()
            || !uses_original_pixels(&self.markup.doc)
            || self.needs_recovery()
        {
            self.schedule();
        }
        let pending = self.take_auto_copy();
        let ticket = ClipTicket::now();
        let message = if as_file {
            snip_render::TOAST_TEXT_PNG_FILE
        } else {
            "Copied to clipboard"
        };
        self.picture_notice = Some((ticket, message));
        if as_file {
            if let Some(input) = self.copy_input(pending) {
                self.auto.copied_by_hand();
                if let Some(copies) = &self.png_copies {
                    copies.request(self.transfer_name(), ticket, self.copy_reply(Some(ticket)))(
                        input,
                    );
                    return;
                }
            }
        } else if let Some(picture) = self.clipboard_picture(pending) {
            self.auto.copied_by_hand();
            self.submit_picture(picture, Some(ticket));
            return;
        }
        warn!("editor: nothing copied: the picture could not be prepared");
        self.show_toast(ToastKind::Problem, COPY_FAILED.into());
    }

    fn submit_picture(&mut self, picture: row_copy::Source, manual: Option<ClipTicket>) {
        let ticket = manual.unwrap_or(self.auto_ticket);
        let done = self.copy_reply(manual);
        let copy = self.copy_image;
        self.row_copies
            .submit(picture, move |pixels| copy(pixels, ticket, done));
    }

    /// Choose which pixels the owner can read directly and which crops
    /// to assemble first so a tiny cutout need not keep its source.
    pub(super) fn clipboard_picture(
        &mut self,
        pending: Option<(u64, Flattening)>,
    ) -> Option<row_copy::Source> {
        let input = self.copy_input(pending)?;
        self.source_for_copy(input)
    }

    pub(super) fn source_for_copy(&mut self, input: SaveInput) -> Option<row_copy::Source> {
        match input {
            SaveInput::Framed(output) => Some(row_copy::Source::Framed(output)),
            SaveInput::Ready(pixels) => Some(row_copy::Source::Ready(pixels)),
            SaveInput::Rows(rows) => {
                // A device recovery can reset the weak copy cache during the hold.
                let revision = self.markup.doc.revision();
                if self.shared_output.revision != revision {
                    self.shared_output.remember_rows(revision, &rows);
                }
                self.shared_output
                    .building
                    .prepare(rows)
                    .or_else(|| self.output_pixels().map(row_copy::Source::Ready))
            }
        }
    }

    /// An untouched picture is ready to copy. For edits, prefer saved pixels
    /// or a pending read-back, then keep new crops or marks as rows.
    pub(super) fn copy_input(&mut self, pending: Option<(u64, Flattening)>) -> Option<SaveInput> {
        let saved = self.take_saved_copy();
        if self.markup.doc.frame().is_some() {
            return saved.or_else(|| self.frame_input(RowRead::Wait, None));
        }
        #[cfg(test)]
        if self.fail_flatten {
            return self.output_pixels().map(SaveInput::Ready);
        }
        self.image.as_ref()?;
        if uses_original_pixels(&self.markup.doc) {
            return Some(SaveInput::Ready(Arc::clone(&self.picture)));
        }
        if !self.needs_recovery() {
            if saved.is_some() {
                return saved;
            }
            let drawing = self.markup.doc.revision();
            if let Some(input) = self.shared_output.for_save(drawing) {
                return Some(input);
            }
            if let Some(mut pending) = pending {
                match self.shared_output.finish_read_back(drawing, &mut pending) {
                    Ok(Some(pixels)) => return Some(SaveInput::Ready(pixels)),
                    Ok(None) => {}
                    Err(e) => warn!("editor: cannot reuse the automatic read-back: {e}"),
                }
            }
            if let Some(rows) = self.painted_rows(drawing, RowRead::Wait) {
                return Some(SaveInput::Rows(rows));
            }
        }
        self.output_pixels().map(SaveInput::Ready)
    }

    pub(super) fn arm_timer(&self, id: usize, wait: Duration) -> bool {
        #[cfg(test)]
        if self.fail_timer == Some(id) {
            return false;
        }
        let ms = u32::try_from(wait.as_nanos().div_ceil(1_000_000)).unwrap_or(u32::MAX);
        // SAFETY: our window and timer, on its thread.
        unsafe { SetTimer(Some(self.hwnd), id, ms, None) != 0 }
    }

    /// A message already in the queue survives cancelling or restarting its timer.
    /// On an early wake, wait out the rest of the newest hold if Windows lets us.
    pub(super) fn timer_due(&self, id: usize, until: Instant) -> bool {
        let remaining = until.saturating_duration_since(self.frame_now());
        remaining.is_zero() || !self.arm_timer(id, remaining)
    }

    /// An automatic copy is due: held for [`State::copy_hold`] after this step (a newer step
    /// restarts the wait), or at once when the hold is zero. A copy still on the graphics
    /// card is dropped meanwhile: the held one has a newer picture.
    pub(super) fn auto_copy_soon(&mut self) {
        if self.copy_hold.is_zero() {
            self.start_auto_copy();
            return;
        }
        self.drop_copy_back();
        self.copy_due = true;
        self.copy_after = self.frame_now() + self.copy_hold;
        if !self.arm_timer(AUTO_COPY_TIMER, self.copy_hold) {
            // No timer: the copy goes now rather than never.
            self.fire_held_copy(true);
        }
    }

    /// The held automatic copy goes, if one is held: at its timer, or at once (`now`) as
    /// the editor loses the activation. While a press is under way (a stroke, a slider) it
    /// waits on: its timer looks again, and the press's own step restarts the wait.
    pub(super) fn fire_held_copy(&mut self, now: bool) {
        if !self.copy_due || (!now && !self.timer_due(AUTO_COPY_TIMER, self.copy_after)) {
            return;
        }
        if self.markup.pressed() || self.crop_drag.is_some() {
            if !now && self.arm_timer(AUTO_COPY_TIMER, self.copy_hold) {
                self.copy_after = self.frame_now() + self.copy_hold;
            }
            return;
        }
        self.cancel_held_copy();
        if !self.auto_copy {
            self.auto.not_copied();
            return;
        }
        self.auto.held_copy_starts();
        self.start_auto_copy();
    }

    /// Drops the held automatic copy and its timer; whether one was held.
    fn cancel_held_copy(&mut self) -> bool {
        if !std::mem::take(&mut self.copy_due) {
            return false;
        }
        // SAFETY: our window and timer; a timer already gone only makes the call fail.
        let _ = unsafe { KillTimer(Some(self.hwnd), AUTO_COPY_TIMER) };
        true
    }

    fn take_saved_copy(&mut self) -> Option<SaveInput> {
        let (revision, input) = self.saved_copy.take()?;
        if self.markup.doc.frame().is_some() && matches!(input, SaveInput::Rows(_)) {
            return None;
        }
        (revision == self.markup.doc.revision()).then_some(input)
    }

    /// Use a saved edit, crop or small black boxes without waiting for
    /// drawing. Other automatic copies still take the asynchronous path.
    pub(super) fn held_picture(&mut self) -> Option<row_copy::Source> {
        if let Some(input) = self.take_saved_copy() {
            return self.source_for_copy(input);
        }
        #[cfg(test)]
        if self.fail_flatten {
            return None;
        }
        if self.markup.doc.frame().is_some() {
            return self.frame_source(RowRead::Ready, None);
        }
        if uses_original_pixels(&self.markup.doc) || self.image.is_none() || self.needs_recovery() {
            return None;
        }
        let drawing = self.markup.doc.revision();
        let input = self.shared_output.for_save(drawing).or_else(|| {
            self.painted_rows(drawing, RowRead::Ready)
                .map(SaveInput::Rows)
        })?;
        self.source_for_copy(input)
    }

    /// Both hiding for Save and closing can be the last turn of this window.
    /// Hand off the final edit now, with its own ticket, before losing the window.
    pub(super) fn flush_closing_copy(&mut self) {
        let pending = self.take_copy_back();
        let due = self.cancel_held_copy() || self.auto.wanted() || pending.is_some();
        if !due || !self.auto_copy {
            return;
        }
        self.auto.held_copy_starts();
        let picture = self.held_picture();
        match picture.or_else(|| self.clipboard_picture(pending)) {
            Some(picture) => self.submit_picture(picture, None),
            None => {
                self.auto.not_copied();
                warn!("editor: the last edits not copied: the picture could not be flattened");
            }
        }
    }

    /// For an automatic copy needing paint, read the drawing back from the graphics
    /// card without waiting for it ([`State::poll_copy`]), through a staging texture made
    /// for it and dropped once its pixels are delivered (a 4K one holds ~33 MB). A copy
    /// still on its way is replaced, in its texture: it never comes.
    pub(super) fn start_auto_copy(&mut self) {
        // The frame first: the edit shows before the copy takes the thread.
        self.schedule();
        if let Some(picture) = self.held_picture() {
            self.drop_copy_back();
            self.submit_picture(picture, None);
            return;
        }
        let original = self.image.is_some() && uses_original_pixels(&self.markup.doc);
        #[cfg(test)]
        let original = original && !self.fail_flatten;
        if original {
            // Undo can remove the last edit while its read-back is still pending.
            self.drop_copy_back();
            self.send_auto_copy(Arc::clone(&self.picture));
            return;
        }
        let keep = self.copy_back.take().and_then(|(_, f)| f.into_kept());
        let started = Instant::now();
        let made = self.image.as_ref().map(|image| {
            start_flatten_image(
                &self.renderer,
                &self.picture,
                image,
                &self.markup.doc,
                Point { x: 0, y: 0 },
                &Region::Rect(self.markup.doc.crop().unwrap_or_else(|| self.full())),
                keep,
            )
        });
        #[cfg(test)]
        let made = match made {
            Some(_) if self.fail_flatten => Some(Err(WinError::new(
                "editor: failed for the test",
                windows::Win32::Foundation::E_FAIL.0,
            ))),
            made => made,
        };
        match made {
            Some(Ok(mut f)) => {
                // A large picture is copied out on the copy thread; this window looks again
                // the moment it is done, not at the timer's next tick.
                let hwnd = self.hwnd.0 as isize;
                f.wake_with(Arc::new(move || {
                    // SAFETY: posting to a window handle is safe from any thread; a window
                    // gone meanwhile only makes the call fail.
                    let _ = unsafe {
                        PostMessageW(
                            Some(HWND(hwnd as *mut core::ffi::c_void)),
                            WM_EDITOR_WAKE,
                            WPARAM(0),
                            LPARAM(0),
                        )
                    };
                }));
                info!(
                    ms = started.elapsed().as_secs_f64() * 1000.0,
                    ready = f.is_ready(),
                    "editor: auto-copy flattening started"
                );
                let ready = f.is_ready();
                self.copy_back = Some((self.markup.doc.revision(), f));
                if ready {
                    // Made on the processor (no drawing): it goes at once.
                    self.poll_copy();
                } else {
                    // SAFETY: our window, on its thread; the timer ends at the picture.
                    unsafe { SetTimer(Some(self.hwnd), COPY_TIMER, USER_TIMER_MINIMUM, None) };
                }
            }
            Some(Err(e)) => {
                warn!("editor: cannot flatten the picture: {e}");
                self.auto.not_copied();
                self.show_toast(ToastKind::Problem, SOMETHING_WENT_WRONG.into());
            }
            // Nothing reaches the clipboard thread, so nothing will answer: the automatic
            // copy must not wait for it.
            None => self.auto.not_copied(),
        }
    }

    /// Takes the automatic copy's picture once the graphics card has copied it back, never
    /// waiting, and hands it to the clipboard's thread.
    pub(super) fn poll_copy(&mut self) {
        #[cfg(test)]
        if self.hold_read_back {
            return;
        }
        let Some((revision, f)) = &mut self.copy_back else {
            return;
        };
        let started = Instant::now();
        let taken = f.poll();
        let b = match taken {
            Ok(None) => return,
            Ok(Some(b)) => b,
            Err(e) => {
                warn!("editor: cannot read the flattened picture back: {e}");
                self.drop_copy_back();
                self.auto.not_copied();
                self.show_toast(ToastKind::Problem, SOMETHING_WENT_WRONG.into());
                return;
            }
        };
        info!(
            ms = started.elapsed().as_secs_f64() * 1000.0,
            "editor: auto-copy read back"
        );
        let b = Arc::new(b);
        // The staging texture is always just the finished source crop. A
        // new frame or an undo while it was pending invalidates the reply.
        if (self.framing.is_some() || self.spot.is_some())
            && self.markup.doc.revision() != *revision
        {
            self.drop_copy_back();
            self.auto.not_copied();
            return;
        }
        if self.markup.doc.frame().is_some() {
            self.drop_copy_back();
            if let Some(output) = self.frame_source(RowRead::Wait, Some(b)) {
                self.submit_picture(output, None);
            } else {
                self.auto.not_copied();
                self.show_toast(ToastKind::Problem, COPY_FAILED.into());
            }
            return;
        }
        self.shared_output.remember(*revision, &b);
        self.drop_copy_back();
        self.send_auto_copy(b);
    }

    /// Take the automatic read-back and stop polling it.
    fn take_copy_back(&mut self) -> Option<(u64, Flattening)> {
        let pending = self.copy_back.take()?;
        // SAFETY: our window and timer; a timer already gone only makes the call fail.
        let _ = unsafe { KillTimer(Some(self.hwnd), COPY_TIMER) };
        Some(pending)
    }

    pub(super) fn drop_copy_back(&mut self) -> bool {
        self.take_copy_back().is_some()
    }

    /// Deliver this edit with the ticket from when it was made. An automatic
    /// reply releases the next copy without showing a manual confirmation.
    fn send_auto_copy(&self, b: Arc<Bitmap>) {
        (self.copy_image)(SaveInput::Ready(b), self.auto_ticket, self.copy_reply(None));
    }

    pub(super) fn copy_reply(&self, manual: Option<ClipTicket>) -> crate::app::CopyDone {
        let answers = Arc::clone(&self.answers);
        let hwnd = self.hwnd.0 as isize;
        Box::new(move |result| {
            if let Err(e) = &result {
                warn!("editor: copy failed: {e}");
            }
            lock(&answers.list).push((manual, CopyEnd::from(&result)));
            answers.wake(hwnd);
        })
    }

    /// Where this window's recognition results go: from the recognition thread into
    /// [`Answers::texts`], then `WM_EDITOR_WAKE`, as the clipboard's answers come.
    pub(super) fn text_sink(&self) -> TextSink {
        let answers = Arc::clone(&self.answers);
        let hwnd = self.hwnd.0 as isize;
        TextSink::new(move |done| {
            lock(&answers.texts).push(done);
            answers.wake(hwnd);
        })
    }

    /// Takes the clipboard's answers: a copy by hand asks for the toast ("Copied to
    /// clipboard", or [`COPY_FAILED`] when it failed; nothing when something newer was copied
    /// meanwhile, which stays); an automatic one lets the newest
    /// wanted copy go. Finished recognitions go to the text state, which keeps only the one
    /// still running.
    pub(super) fn read_answers(&mut self, force: bool) -> bool {
        if !force && !self.answers.pending.swap(false, Ordering::AcqRel) {
            return true;
        }
        if force {
            self.answers.pending.store(false, Ordering::Release);
        }
        self.row_copies.reap();
        self.frame_answers();
        self.poll_text_copy();
        let texts: Vec<Done> = std::mem::take(&mut *lock(&self.answers.texts));
        for done in texts {
            self.text_done(done);
        }
        let all = self.read_saves();
        if self.closing && (!all || self.saves_out == 0) {
            self.finish_closing(all);
            if self.closed {
                return all;
            }
        }
        let answers = std::mem::take(&mut *lock(&self.answers.list));
        for (manual, copied) in answers {
            if let Some(ticket) = manual {
                match copied {
                    CopyEnd::Copied => {
                        if let Some((latest, message)) = self.picture_notice
                            && ticket == latest
                        {
                            self.show_toast(ToastKind::Done, message.into());
                        }
                    }
                    CopyEnd::Newer => {}
                    CopyEnd::Failed => self.show_toast(ToastKind::Problem, COPY_FAILED.into()),
                }
            } else if self.auto.answered() {
                if self.auto_copy {
                    self.auto_copy_soon();
                } else {
                    // Turned off meanwhile: the wanted copy never goes.
                    self.auto.not_copied();
                }
            }
        }
        all
    }

    /// Takes the background saves' answers; false when one of them failed.
    fn read_saves(&mut self) -> bool {
        let saves = std::mem::take(&mut *lock(&self.answers.saves));
        // A newer export may have failed before it could start its writer.
        let newer_failed = self.failed_save && self.saving_to.is_none();
        self.saves_out = self.saves_out.saturating_sub(saves.len());
        if self.saves_out == 0 {
            self.saving_to = None;
        }
        let mut all = true;
        for (revision, outcome, finished) in saves {
            all &= self.saved(revision, outcome, finished, newer_failed);
        }
        all
    }

    pub(super) fn join_save(&mut self) {
        if let Some(running) = self.save_running.take() {
            #[cfg(test)]
            if let Some(release) = self.release_at_join.take() {
                assert!(release.send(()).is_ok(), "the save was no longer waiting");
            }
            let _ = running.join();
        }
    }

    /// Waits for the background saves still running and takes their answers; false when one
    /// of them failed.
    pub(super) fn finish_saves(&mut self) -> bool {
        self.join_save();
        let all = self.read_saves();
        // None runs any more, also when one ended without an answer.
        if self.saves_out != 0 {
            self.markup.doc.mark_saved_revision(None);
        }
        (self.saving_to, self.saves_out) = (None, 0);
        all
    }

    /// "Save as" (Ctrl+S) opens the dialog in the file's folder with its name, or
    /// with a new screenshot name. True when the picture was saved.
    pub(super) fn save_as(&mut self, how: Saving) -> bool {
        #[cfg(test)]
        if let Some(path) = self.test_save_path.take() {
            return self.save_with(Replacement::checked(path), ImageFormat::Png, how);
        }
        #[cfg(test)]
        if let Some(asked) = &mut self.test_picker_cancelled {
            *asked = true;
            return false;
        }
        self.end_press();
        let folder = self
            .file
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let suggested = self
            .file
            .as_deref()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                snip_output::file_name(Kind::Screenshot, crate::app::local_now(), "png")
            });
        let suggested = if self.markup.doc.frame().is_some() && !self.file_framed {
            let stem = Path::new(&suggested)
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            format!("{stem} - framed.png")
        } else {
            suggested
        };
        let Some((path, format)) =
            snip_output::save_as_dialog_in(self.hwnd.0 as isize, &suggested, folder.as_deref())
        else {
            return false;
        };
        self.save_with(Replacement::checked(path), format, how)
    }

    /// Where Save (or Save in the close question) writes without opening Save as: always
    /// the newest in-flight Save as or the editor's current file, never an older one, and
    /// never letting a framed picture silently replace an unframed file.
    pub(super) fn save_destination(&self, how: Saving) -> Option<&Path> {
        // After a failed Save as, accepting the close question must never
        // redirect the failed write to the original file.
        if self.failed_save && how == Saving::Wait {
            return None;
        }
        let (path, framed) = if self.saves_out > 0 {
            // A newer request may have failed before an older writer finished.
            let (request, revision) = self.saving_to.as_ref()?;
            (request.path(), revision.framed)
        } else {
            (self.file.as_deref()?, self.file_framed)
        };
        if self.markup.doc.frame().is_some() && !framed {
            return None;
        }
        Some(path)
    }

    /// "Save" in More: over the open file, or the one a Save as is still writing (its save
    /// goes first, so nothing waits, and the file open before stays as it is should that one
    /// fail). Without an eligible one, Save as.
    pub(super) fn save_over_file(&mut self, how: Saving) -> bool {
        let Some(path) = self.save_destination(how) else {
            return self.save_as(how);
        };
        let format = snip_output::format_of(path).unwrap_or(ImageFormat::Png);
        // Follow the pending request so a late arrival at a new name stays safe.
        let request = match &self.saving_to {
            Some((running, _)) => running.follow(),
            None => Replacement::new(path.to_owned()),
        };
        self.save_with(request, format, how)
    }

    /// Save and the close question both write the same immutable rows.
    /// The caller decides whether to wait for the file.
    pub(super) fn save_input(&mut self, drawing: u64, original: bool) -> Option<SaveInput> {
        if self.markup.doc.frame().is_some() {
            return self.frame_input(RowRead::Wait, None);
        }
        #[cfg(test)]
        if self.fail_flatten {
            return self.save_pixels(drawing).map(SaveInput::Ready);
        }
        // An automatic read already started can supply this save. While
        // its timer is still running the save can supply the copy instead.
        let reading = self.auto_copy && self.copy_back.is_some();
        if !reading && !original && self.image.is_some() && !self.needs_recovery() {
            if let Some(saved) = self.shared_output.for_save(drawing) {
                return Some(saved);
            }
            if let Some(rows) = self.painted_rows(drawing, RowRead::Wait) {
                return Some(SaveInput::Rows(rows));
            }
        }
        self.save_pixels(drawing).map(SaveInput::Ready)
    }

    /// The same immutable crop and replacement rows serve Save and Copy.
    /// On any failure both commands fall back to a normal flattening.
    pub(super) fn painted_rows(
        &mut self,
        drawing: u64,
        timing: RowRead,
    ) -> Option<Arc<snip_output::save::EditedPicture>> {
        if self.markup.doc.frame().is_some() {
            return None;
        }
        let bounds = self.markup.doc.crop().unwrap_or_else(|| self.full());
        let paint = match timing {
            RowRead::Ready => snip_render::ready_rows,
            RowRead::Wait => snip_render::painted_rows,
        };
        let rows = paint(
            &self.renderer,
            &self.picture,
            self.image.as_ref()?,
            &self.markup.doc,
            bounds,
        )?;
        let picture = Arc::new(snip_output::save::EditedPicture::new(
            Arc::clone(&self.picture),
            bounds,
            rows,
        )?);
        self.shared_output.remember_rows(drawing, &picture);
        Some(picture)
    }

    /// The automatic copy can supply a save of the same edit. Keep its
    /// ticket and timer in place until the usual handoff in `save_to`.
    pub(super) fn save_pixels(&mut self, drawing: u64) -> Option<Arc<Bitmap>> {
        #[cfg(test)]
        if self.fail_flatten {
            return self.output_pixels();
        }
        if self.auto_copy
            && self.image.is_some()
            && !self.needs_recovery()
            && let Some(pending) = &mut self.copy_back
        {
            match self.shared_output.finish_read_back(drawing, pending) {
                Ok(Some(pixels)) => return Some(pixels),
                Ok(None) => {}
                Err(e) => {
                    warn!("editor: cannot finish the automatic copy for Save: {e}");
                    // Retry normally. If this also fails, no timer can
                    // finish the consumed read-back.
                    let fresh = self.output_pixels();
                    if fresh.is_none() {
                        self.drop_copy_back();
                        self.auto.not_copied();
                    }
                    return fresh;
                }
            }
        }
        self.output_pixels()
    }

    #[cfg(test)]
    pub(super) fn save_to(&mut self, path: PathBuf, format: ImageFormat, how: Saving) -> bool {
        self.save_with(Replacement::new(path), format, how)
    }

    /// Saves the picture as it is now to `request`. Waiting (`how`), true once saved; in the
    /// background, the file is encoded and written on a thread of its own and its answer
    /// comes through [`Answers::saves`] ([`State::saved`]): true once it is under way. Saves
    /// are written in the order asked for, so an older drawing never lands on a newer one.
    fn save_with(&mut self, request: Replacement, format: ImageFormat, how: Saving) -> bool {
        if let Some(id) = self.capture {
            self.requests.push(EditorRequest::CaptureSaving(id));
        }
        self.saving_to = None;
        if request.path().file_name().is_none() {
            self.save_failed_with(SAVE_FAILED);
            return false;
        }
        let drawing = self.markup.doc.revision();
        let revision = SaveRevision {
            drawing,
            // Erase all can restore the original pixels at a different revision.
            original: uses_original_pixels(&self.markup.doc),
            framed: self.markup.doc.frame().is_some(),
        };
        let Some(b) = self.save_input(drawing, revision.original) else {
            self.save_failed_with(SAVE_FAILED);
            return false;
        };
        if revision.framed {
            self.markup.doc.finish_frame();
        }
        if self.auto_copy {
            if let SaveInput::Framed(output) = &b
                && self.drop_copy_back()
            {
                self.submit_picture(row_copy::Source::Framed(output.clone()), None);
            } else if let SaveInput::Ready(pixels) = &b
                && self.drop_copy_back()
            {
                // The hold already ended. No reason to wait for the same pixels twice.
                self.send_auto_copy(Arc::clone(pixels));
            } else if self.copy_due || self.auto.wanted() {
                self.saved_copy = Some((drawing, b.clone()));
            }
        }
        if how == Saving::Background {
            let answers = Arc::clone(&self.answers);
            let hwnd = self.hwnd.0 as isize;
            #[cfg(test)]
            let gate = self.save_gate.take();
            // Shared, so it is still here to wait for should the thread not start.
            let before = Arc::new(Mutex::new(self.save_running.take()));
            let earlier = Arc::clone(&before);
            // The session's end waits for it.
            let counted = crate::app::CountedWork::save();
            let background = request.clone();
            let pixels = b.clone();
            let job = move || {
                let _counted = counted;
                let earlier = lock(&earlier).take();
                if let Some(earlier) = earlier {
                    let _ = earlier.join();
                }
                #[cfg(test)]
                if let Some(gate) = gate {
                    let _ = gate.recv();
                }
                let started = Instant::now();
                let outcome = write_over(&pixels, &background, format);
                let finished = Instant::now();
                info!(
                    ms = finished.duration_since(started).as_secs_f64() * 1000.0,
                    "editor: encoded and written in the background"
                );
                lock(&answers.saves).push((revision, outcome, finished));
                // The file is written even if the window closed in the meantime.
                answers.wake(hwnd);
            };
            match std::thread::Builder::new()
                .name("snip-editor-save".into())
                .spawn(job)
            {
                Ok(running) => {
                    self.save_running = Some(running);
                    self.saving_to = Some((request, revision));
                    self.saves_out += 1;
                    return true;
                }
                // Save on this thread if the worker cannot start.
                Err(e) => warn!("editor: no thread to save on, saving here: {e}"),
            }
            self.save_running = before.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
        self.finish_saves();
        let outcome = write_over(&b, &request, format);
        self.saved(revision, outcome, Instant::now(), false)
    }

    /// A successful write moves the clean point to its own revision, wherever
    /// Undo or Redo took the drawing while it ran. A failure leaves it alone.
    fn saved(
        &mut self,
        revision: SaveRevision,
        outcome: SaveOutcome,
        finished: Instant,
        newer_failed: bool,
    ) -> bool {
        self.failed_save = newer_failed || !matches!(outcome, SaveOutcome::Saved(_));
        match outcome {
            SaveOutcome::Saved(saved) => {
                info!("editor: saved");
                if let Some(id) = self.capture {
                    let path = revision.original.then(|| saved.clone());
                    self.requests
                        .push(EditorRequest::CaptureResolved(id, finished, path));
                }
                if !newer_failed {
                    self.show_toast(ToastKind::Done, "File saved".into());
                }
                self.markup.doc.mark_saved_revision(Some(revision.drawing));
                self.file = Some(saved);
                self.file_framed = revision.framed;
                let title = HSTRING::from(window_title(self.file.as_deref()));
                // SAFETY: our window; the string lives through the call.
                let _ = unsafe { SetWindowTextW(self.hwnd, &title) };
                true
            }
            SaveOutcome::NeedsOtherFolder {
                stage: snip_output::SaveStage::Superseded,
                ..
            } => {
                note_kept(|k| k.save_failed = true);
                self.show_toast(ToastKind::Problem, "A newer save replaced this file".into());
                false
            }
            SaveOutcome::NeedsOtherFolder { kind, .. } => {
                warn!(?kind, "editor: not saved");
                self.save_failed_with(save_failed_text(kind));
                false
            }
        }
    }

    /// A save failed: it says so in the toast, as every message of the window.
    fn save_failed_with(&mut self, text: &'static str) {
        self.failed_save = true;
        note_kept(|k| k.save_failed = true);
        self.end_press();
        warn!("editor: {text}");
        self.show_toast(ToastKind::Problem, text.into());
    }
}

pub(super) fn copy_image_now(input: SaveInput, ticket: ClipTicket, done: crate::app::CopyDone) {
    // Held past the hand-over: freeing large rows first would delay the placement.
    let framed;
    let dib = match input {
        SaveInput::Ready(pixels) => snip_output::Dib::Of(pixels),
        SaveInput::Rows(rows) => snip_output::Dib::Rows(rows),
        // This arm runs on the row-copy worker, before clipboard placement.
        SaveInput::Framed(output) => {
            framed = output;
            match framed.pixels() {
                Some(pixels) => snip_output::Dib::Of(pixels),
                None => {
                    return done(Err(WinError::new(
                        "could not compose the frame",
                        windows::Win32::Foundation::E_FAIL.0,
                    )
                    .into()));
                }
            }
        }
    };
    snip_output::copy_timed(dib, ticket, move |r, _| done(r));
}

/// Every editor save replaces the open file or the one chosen in Save as.
fn write_over(b: &SaveInput, request: &Replacement, format: ImageFormat) -> SaveOutcome {
    match b {
        SaveInput::Ready(pixels) => {
            request.write(&snip_output::encode_for_file(pixels, format), format)
        }
        SaveInput::Rows(rows) => rows.write(request, format),
        SaveInput::Framed(output) => match output.pixels() {
            Some(pixels) => request.write(&snip_output::encode_for_file(&pixels, format), format),
            None => request.write(&[], format),
        },
    }
}
