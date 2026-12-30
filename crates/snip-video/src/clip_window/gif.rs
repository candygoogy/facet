//! The GIF panel in the clip window: Ctrl+G or Create GIF opens it over
//! the clip bar (the too-long dialog first for a clip, or kept part, over 30 s); the size
//! estimate, Export and Copy run on workers that report back as the trim does
//! ([`Done`]); the panel, the dialog, the "…" turning into the size and the buttons
//! turning into the progress row all fade (the flyouts' 250 ms in and 167 ms out, the
//! tooltips' 167 ms cross-fade). The dialog's Continue opens the panel at once, under the
//! dialog as it fades out.
//!
//! The pure part (the choice, the estimates, the work) is [`crate::gif_panel`].

use super::*;

use std::cell::Cell;

use snip_media::{
    GIF_MAX_SECONDS, GifSizes, estimate_gif_sizes, export_gif_to, release_gif_device,
};
use snip_render::{
    GIF_WIDTHS, GifPanelState, gif_too_long_dialog, paint_gif_too_long_dialog, segment_glide,
};

use super::temp_work::TempWorker;
use crate::gif_panel::{
    COPIES_KEPT, COPY_FOLDER, GIF_FAILED, GifPanel, copy_path, gif_name, keep_newest, remember,
    remembered,
};

/// Size estimates a window keeps (clip, range and width each).
const ESTIMATES_KEPT: usize = 12;

/// The G and E keys.
const VK_G: u16 = 0x47;
const VK_E: u16 = 0x45;

/// Export's Save dialog: owner window, suggested name, folder; the path chosen.
pub type SaveDialog = Arc<dyn Fn(isize, &str, &Path) -> Option<PathBuf> + Send + Sync>;
/// Puts files on the clipboard.
pub type Clipboard = Arc<dyn Fn(&[PathBuf]) -> Result<(), ClipError> + Send + Sync>;

/// What the GIF panel's workers call outside the process: the real ones by default; tests
/// put their own in ([`ClipWindow::set_gif_seams`]).
#[derive(Clone)]
pub struct GifSeams {
    /// Export's Save dialog.
    pub save_dialog: SaveDialog,
    /// On request, returns the publisher bound to the requested clipboard ticket.
    pub clipboard: Arc<dyn Fn() -> Clipboard + Send + Sync>,
    /// Where Copy writes its GIFs; `None`: the data folder's `gif` folder.
    pub copy_folder: Option<PathBuf>,
}

impl Default for GifSeams {
    fn default() -> GifSeams {
        GifSeams {
            save_dialog: Arc::new(snip_output::save_gif_dialog),
            // Capture the ticket on the window thread. Only publication waits for encoding.
            clipboard: Arc::new(|| {
                let ticket = ClipTicket::now();
                Arc::new(move |paths| snip_output::copy_files_asked(paths, ticket))
            }),
            copy_folder: None,
        }
    }
}

impl GifSeams {
    fn request_copy(&self) -> Clipboard {
        (self.clipboard)()
    }
}

/// How a GIF job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GifEnd {
    /// Exported. The rename committed a user file, possibly replacing another one.
    Done(PathBuf),
    /// Copied and on the clipboard: done for good. Nothing removes this GIF, whatever
    /// comes after (a cancel, a closed window, a stale end): the clipboard points to it.
    Copied(PathBuf),
    /// Written, but something copied meanwhile stays on the clipboard: no file, and no
    /// failure either.
    Newer,
    /// Cancelled (or Export's dialog closed): no file.
    Cancelled,
    /// Failed: no file.
    Failed,
}

/// The user copied something else while the GIF was made: that stays on the clipboard.
const NEWER_KEPT: &str = "GIF not copied, you copied something newer";

fn log_gif_end(t0: Instant, copying: bool, end: &GifEnd) {
    info!(
        ms = t0.elapsed().as_millis() as u64,
        copying,
        outcome = match end {
            GifEnd::Done(_) => "exported",
            GifEnd::Copied(_) => "copied",
            GifEnd::Newer => "newer copy",
            GifEnd::Cancelled => "cancelled",
            GifEnd::Failed => "failed",
        },
        "clip: GIF ended"
    );
}

/// What a Ctrl+G or Create GIF request should do right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GifRequest {
    /// Close the open panel.
    Close,
    /// Open the panel (or too-long dialog) now, with `from_keys`.
    Open(bool),
    /// Do nothing now (blocked, or waiting for the clip to finish loading).
    Wait,
}

/// The window's GIF panel and its motion.
pub(super) struct GifUi {
    /// The panel (while it asks, opens, shows or closes).
    pub(super) panel: Option<GifPanel>,
    /// The panel's controls, placed.
    bar: Option<Bar>,
    /// The too-long dialog's controls, placed.
    dialog: Option<Bar>,
    shown: SlideFlyout,
    dialog_shown: Presence,
    /// Button, radio-card and chip blends inside the panel and the too-long dialog.
    panel_anims: BarAnimations,
    dialog_anims: BarAnimations,
    /// Checked radio dot radii (`[High, Low]`): 6 -> 7 -> 5 DIP over 83 ms decelerate.
    radio_dots: [ScalarBlend; 2],
    /// The width chips' raised thumb, at the chosen width's index (`0.0..=2.0`): the
    /// segmented controls' glide ([`segment_glide`]).
    width_pill: ScalarBlend,
    /// Smoothed progress bar fill (`0.0..=1.0`) over 167 ms decelerate.
    progress_chase: ScalarBlend,
    /// "…" turning into the size, and the buttons into the progress row.
    size: Presence,
    work: Presence,
    /// "N seconds · W × H px" cross-fading from the size before the width changed
    /// (`dims_ghost`), as the file size beside it fades ([`TIP`]).
    dims: Presence,
    /// The size faded from, and how visible it was when `dims` began.
    dims_ghost: Option<(Size, f32)>,
    /// The progress row as it was, while it fades back into the buttons (a failure) or the
    /// panel closes on a finished job.
    work_ghost: Option<(bool, u8)>,
    /// The size as it was (or "Size unknown", `None`), while it fades back into "…" (a
    /// width not estimated yet).
    size_ghost: Option<Option<u64>>,
    /// Estimates made in this window: clip, range, width.
    cache: Vec<(PathBuf, Option<TrimRange>, u32, GifSizes)>,
    backdrop: Backdrop,
    dialog_backdrop: Backdrop,
    pressed: Option<ControlId>,
    /// Something of the panel moved at the last frame.
    moved: bool,
    /// Dialog smoke opacity moved at the last frame (only smoke changes need `whole = true`).
    dialog_smoke_moved: bool,
    /// Ctrl+G or Create GIF asked while the clip was still opening (`from_keys`): opened
    /// once the player is ready. A second press before then takes it back.
    queued: Option<bool>,
    pub(super) seams: GifSeams,
}

impl GifUi {
    /// Windows' "Animation effects" turned `on` or off: turned off, the panel, its dialog
    /// and their texts are where they go at once, nothing fading out.
    pub(super) fn set_enabled(&mut self, on: bool) {
        self.shown.set_enabled(on);
        self.dialog_shown.set_enabled(on);
        self.panel_anims.set_enabled(on);
        self.dialog_anims.set_enabled(on);
        self.size.set_enabled(on);
        self.work.set_enabled(on);
        self.dims.set_enabled(on);
        if !on {
            self.dims_ghost = None;
            self.work_ghost = None;
            self.size_ghost = None;
        }
    }

    pub(super) fn new(animate: bool) -> GifUi {
        GifUi {
            panel: None,
            bar: None,
            dialog: None,
            shown: SlideFlyout::new(animate),
            dialog_shown: Presence::new(DIALOG, animate),
            panel_anims: BarAnimations::new(animate),
            dialog_anims: BarAnimations::new(animate),
            radio_dots: [ScalarBlend::new(6.0, STATE_BLEND); 2],
            width_pill: segment_glide(1.0),
            progress_chase: ScalarBlend::new(0.0, FAST_EASE),
            size: Presence::new(TIP, animate),
            work: Presence::new(TIP, animate),
            dims: Presence::shown_at_once(TIP, animate),
            dims_ghost: None,
            work_ghost: None,
            size_ghost: None,
            cache: Vec::new(),
            backdrop: Backdrop::new(0.0),
            dialog_backdrop: Backdrop::new(0.0),
            pressed: None,
            moved: false,
            dialog_smoke_moved: false,
            queued: None,
            seams: GifSeams::default(),
        }
    }

    pub(super) fn new_backdrops(&mut self) {
        self.backdrop = Backdrop::new(0.0);
        self.dialog_backdrop = Backdrop::new(0.0);
    }

    pub(super) fn has_visible_ui(&self) -> bool {
        self.bar.is_some() || self.dialog.is_some()
    }

    /// Decides what Ctrl+G or Create GIF (`from_keys`) does given whether the clip is
    /// `ready` (player loaded, frames > 0, not preparing), `opening` (still loading or
    /// waiting on a stand-in), or `blocked` (trim running, deleting, or closed). While
    /// `opening` and not `ready`, the press is remembered (a second press takes it back)
    /// and opened by [`Self::finish_load`].
    pub(super) fn request_open(
        &mut self,
        ready: bool,
        opening: bool,
        blocked: bool,
        from_keys: bool,
    ) -> GifRequest {
        let open = self.panel.as_ref().is_some_and(|g| !g.asking) && self.shown.shown();
        if open {
            let working = self.panel.as_ref().is_some_and(GifPanel::working);
            return if working {
                GifRequest::Wait
            } else {
                GifRequest::Close
            };
        }
        if self.dialog_shown.shown() || blocked {
            return GifRequest::Wait;
        }
        if !ready {
            if opening {
                self.queued = if self.queued.is_some() {
                    None
                } else {
                    Some(from_keys)
                };
            }
            return GifRequest::Wait;
        }
        self.queued = None;
        GifRequest::Open(from_keys)
    }

    /// Once a load ends (`ready`, not `blocked`), returns any queued `from_keys` request
    /// and clears it.
    pub(super) fn finish_load(&mut self, ready: bool, blocked: bool) -> Option<bool> {
        let from_keys = self.queued.take()?;
        (ready && !blocked && !self.dialog_shown.shown()).then_some(from_keys)
    }

    /// Drops any queued request (Esc, window close). Returns whether one was queued.
    pub(super) fn cancel_queued(&mut self) -> bool {
        self.queued.take().is_some()
    }

    fn running(&self, now: Instant, animate: bool) -> bool {
        self.shown.running(now)
            || self.dialog_shown.running(now)
            || self.size.running(now)
            || self.work.running(now)
            || self.dims.running(now)
            || self.panel_anims.running(now)
            || self.dialog_anims.running(now)
            || self.radio_dots[0].running(now, animate)
            || self.radio_dots[1].running(now, animate)
            || self.width_pill.running(now, animate)
            || self.progress_chase.running(now, animate)
    }

    /// The too-long dialog's Continue at `now`: the dialog fades out and the panel opens at
    /// once, under it (it is painted first), as a flyout replaced by another does.
    fn dialog_continues(&mut self, now: Instant) {
        self.dialog_shown.set(false, now);
        self.shown.set(true, now);
    }

    /// The too-long dialog's motion at `now`: its buttons' blends, and its opacity and its
    /// scale's progress each on their own curve, as a flyout's opacity and slide (closing,
    /// it fades out evenly while its scale accelerates).
    fn dialog_motion(&self, now: Instant) -> Motion {
        let mut m = self.dialog_anims.motion(now);
        set_flyout_motion(&mut m, &self.dialog_shown, now);
        m
    }

    /// Whether it needs frames: moving, or one more after it moved.
    pub(super) fn moving(&self, now: Instant, animate: bool) -> bool {
        self.moved || self.dialog_smoke_moved || self.running(now, animate)
    }

    /// The width changed while "N seconds · W × H px" showed `dims_before` (fading in, if a
    /// width changed a moment ago, over the size before it): the new size cross-fades in
    /// over what is on screen. Of the two sizes a fade under way shows, the more visible
    /// stays as the ghost at the opacity it has, so a second click never snaps the text.
    fn width_changed(&mut self, dims_before: Size, now: Instant, animate: bool) {
        let shown = GifUi::amount(&self.dims, now);
        self.dims_ghost = Some(match self.dims_ghost_at(now) {
            Some((was, opacity)) if opacity > shown => (was, opacity),
            _ => (dims_before, shown),
        });
        self.dims = Presence::new(TIP, animate);
        self.dims.set(true, now);
    }

    /// The size the dims fade from and how visible it is at `now`, while the fade runs.
    fn dims_ghost_at(&self, now: Instant) -> Option<(Size, f32)> {
        let (was, from) = self.dims_ghost?;
        Some((was, from * (1.0 - GifUi::amount(&self.dims, now))))
    }

    /// How far a presence is in, 0.0 to 1.0.
    fn amount(p: &Presence, now: Instant) -> f32 {
        match p.at(now) {
            Some(a) => a.opacity.clamp(0.0, 1.0),
            None if p.shown() => 1.0,
            None => 0.0,
        }
    }
}

/// The continuous chip index for `width` in `GIF_WIDTHS`.
fn width_index(width: u32) -> f32 {
    GIF_WIDTHS.iter().position(|&w| w == width).unwrap_or(0) as f32
}

fn gif_feedback(cancel: &AtomicBool, percent: &dyn Fn(u8)) -> impl Fn(f32) -> bool {
    let told = Cell::new(0u8);
    move |share| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let p = ((share * 100.0).floor() as u32).min(100) as u8;
        // A retry with a fresh device starts again at the first picture.
        if p > told.get() {
            told.set(p);
            percent(p);
            // At 100% this is the last check before replacing the destination.
            return !cancel.load(Ordering::Relaxed);
        }
        true
    }
}

/// Export or Copy's GIF of `src` (`range`, `opts`) into `to` (through a temporary beside
/// it); `percent` is told each whole percent. Cancellation up to the final progress
/// check leaves the destination alone. An export already placed is kept.
fn write_gif(
    src: &Path,
    range: Option<TrimRange>,
    opts: snip_media::GifOptions,
    target: snip_media::Destination<'_>,
    cancel: &AtomicBool,
    percent: &dyn Fn(u8),
) -> GifEnd {
    // The job can be cancelled while the Save dialog is still open.
    if cancel.load(Ordering::Relaxed) {
        return GifEnd::Cancelled;
    }
    let to = target.path();
    let r = export_gif_to(src, range, opts, target, gif_feedback(cancel, percent));
    match r {
        Ok(()) => GifEnd::Done(to.to_path_buf()),
        Err(MediaError::Cancelled) => GifEnd::Cancelled,
        Err(e) => {
            warn!(kind = e.category(), "clip: cannot make the GIF");
            GifEnd::Failed
        }
    }
}

impl State {
    // ---------- The GIF panel ----------

    /// Whether the GIF panel shows (not closing, not asking).
    pub(super) fn gif_open(&self) -> bool {
        self.gif.panel.as_ref().is_some_and(|g| !g.asking) && self.gif.shown.shown()
    }

    pub(super) fn gif_asking(&self) -> bool {
        self.gif.dialog_shown.shown()
    }

    fn gif_working(&self) -> bool {
        self.gif.panel.as_ref().is_some_and(GifPanel::working)
    }

    /// Opens a queued GIF panel once the clip finishes loading (or drops it on failure).
    pub(super) fn gif_finish_load(&mut self, now: Instant) {
        let ready = self.player.is_some() && self.frames > 0 && !self.preparing();
        let blocked =
            self.closed || self.trim_job.is_some() || self.deleting || self.delete_ask.asking();
        if let Some(from_keys) = self.gif.finish_load(ready, blocked) {
            self.gif_requested(now, from_keys);
        }
    }

    /// Ctrl+G, Create GIF: the panel (or, for more than 30 s, the too-long dialog first),
    /// over the kept part in trim mode. Again while it shows: it closes.
    pub(super) fn gif_requested(&mut self, now: Instant, from_keys: bool) {
        let ready = self.player.is_some() && self.frames > 0 && !self.preparing();
        let opening = self.not_ready || self.loading;
        let blocked =
            self.closed || self.trim_job.is_some() || self.deleting || self.delete_ask.asking();
        let from_keys = match self.gif.request_open(ready, opening, blocked, from_keys) {
            GifRequest::Close => {
                self.close_gif(now);
                return;
            }
            GifRequest::Wait => return,
            GifRequest::Open(k) => k,
        };
        if self.flyout_open() {
            self.close_flyout(now);
        }
        if self.timeline_hover || self.handle_hover.is_some() {
            self.timeline_hover = false;
            self.handle_hover = None;
            self.sync_timeline_motion(now);
        }
        self.rest_on(None, now);
        self.tip_presence.set(false, now);
        let range = self.trim.map(|t| t.range);
        let mut panel = GifPanel::open(self.video, self.fps(), self.frames, range, remembered());
        // Estimates made before for this clip and range are taken again.
        for (path, r, w, s) in &self.gif.cache {
            if *path == self.path && *r == range {
                panel.seed(*w, *s);
            }
        }
        info!(asking = panel.asking, "clip: GIF");
        let asking = panel.asking;
        self.gif.panel = Some(panel);
        self.gif.work_ghost = None;
        if asking {
            self.gif.dialog_shown.set(true, now);
            self.gif.dialog_backdrop = Backdrop::new(0.0);
            self.focus = from_keys.then_some(ControlId::GifContinue);
            self.relayout_gif();
            let mut anims = BarAnimations::new(self.animate);
            if let Some(d) = &self.gif.dialog {
                anims.bar_at_once(d);
                anims.update(d, None, now);
            }
            self.gif.dialog_anims = anims;
            self.bar.hover(None);
            self.whole = true;
        } else {
            self.show_gif_panel(now, from_keys);
        }
    }

    fn show_gif_panel(&mut self, now: Instant, from_keys: bool) {
        self.gif.size = if self.gif_bytes_known() {
            // Estimate already cached: show settled at 1.0 without fading from "…".
            settled_presence(TIP, self.animate, now)
        } else {
            Presence::new(TIP, self.animate)
        };
        self.gif.work = Presence::new(TIP, self.animate);
        self.gif.size_ghost = None;
        self.gif.dims = Presence::shown_at_once(TIP, self.animate);
        self.gif.dims_ghost = None;
        self.gif.progress_chase.snap(0.0);
        if let Some(g) = &self.gif.panel {
            self.gif.width_pill.snap(width_index(g.choice.width));
        }
        for dot in &mut self.gif.radio_dots {
            dot.snap(6.0);
        }
        self.gif.shown.set(true, now);
        self.gif.backdrop = Backdrop::new(0.0);
        self.focus = if from_keys {
            self.gif
                .panel
                .as_ref()
                .map(|g| quality_id(g.choice.quality))
        } else {
            None
        };
        self.relayout_gif();
        let mut anims = BarAnimations::new(self.animate);
        if let Some(b) = &self.gif.bar {
            anims.bar_at_once(b);
            anims.update(b, None, now);
        }
        self.gif.panel_anims = anims;
        self.sync_gif_radio_dots(now);
        self.bar.hover(None);
        self.parts.push(self.time_area());
        self.gif_estimate();
    }

    fn gif_bytes_known(&self) -> bool {
        self.gif.panel.as_ref().is_some_and(GifPanel::size_settled)
    }

    /// The panel closes (Esc, a click outside, Create GIF again, a finished job): its
    /// estimate stops.
    fn close_gif(&mut self, now: Instant) {
        if let Some(r) = self.gif_area() {
            self.parts.push(r);
        }
        if let Some(g) = self.gif.panel.as_mut() {
            g.stop_estimate();
        }
        // The device kept between the estimates and the export goes with the panel.
        release_gif_device();
        self.gif.shown.set(false, now);
        self.gif.pressed = None;
        if self.focus.is_some_and(is_gif_control) {
            self.focus = (self.trim.is_none()).then_some(ControlId::ClipGif);
        }
        if !self.animate {
            self.drop_gif();
        }
        // A resize or playback change behind the panel may have disabled
        // Share. Re-evaluate the finished export before returning focus.
        self.relayout_bar();
    }

    fn drop_gif(&mut self) {
        if let Some(r) = self.gif_area() {
            self.parts.push(r);
        }
        self.gif.panel = None;
        self.gif.bar = None;
        self.gif.work_ghost = None;
    }

    /// The too-long dialog's Continue (`go_on`) or Cancel.
    fn gif_answer(&mut self, go_on: bool, now: Instant) {
        let Some(panel) = self.gif.panel.take() else {
            return;
        };
        let from_keys = self.focus.is_some();
        self.gif.dialog_shown.set(false, now);
        self.gif.pressed = None;
        self.whole = true;
        match panel.answer(go_on) {
            Some(p) => {
                self.gif.panel = Some(p);
                // At once, under the leaving dialog and its smoke.
                self.gif.dialog_continues(now);
                self.show_gif_panel(now, from_keys);
            }
            None => {
                self.focus = (from_keys && self.trim.is_none()).then_some(ControlId::ClipGif);
                self.relayout_bar();
                self.relayout_gif();
            }
        }
    }

    /// The panel's area, its shadow and slide included.
    fn gif_area(&self) -> Option<Rect> {
        self.gif
            .bar
            .as_ref()
            .map(|b| grow(b.rect, self.px(SHADOW_DIP)))
    }

    /// The too-long dialog's box and its shadow (for dirty-rect repaints while settled).
    fn dialog_area(&self) -> Option<Rect> {
        self.gif
            .dialog
            .as_ref()
            .map(|d| grow(d.rect, self.px(SHADOW_DIP)))
    }

    /// Updates the checked radio card's inner dot (6 -> 7 hover -> 5 press, 83 ms decelerate).
    fn sync_gif_radio_dots(&mut self, now: Instant) {
        let working = self.gif_working();
        let mut dirty = false;
        for (i, id) in [ControlId::GifHigh, ControlId::GifLow]
            .into_iter()
            .enumerate()
        {
            let target = self
                .gif
                .bar
                .as_ref()
                .filter(|_| self.gif_open() && !working)
                .and_then(|b| b.controls.iter().find(|c| c.id == id))
                .filter(|c| c.state == ControlState::Checked)
                .map_or(6.0, |c| {
                    if self.gif.pressed == Some(id) {
                        5.0
                    } else if self.pointer.is_some_and(|p| c.rect.contains(p)) {
                        7.0
                    } else {
                        6.0
                    }
                });
            dirty |= self.gif.radio_dots[i].set(target, now, self.animate);
        }
        if dirty && let Some(r) = self.gif_area() {
            self.parts.push(r);
        }
    }

    /// What the panel shows at `now`, its cross-fades included.
    fn gif_view(&self, now: Instant) -> Option<GifPanelState> {
        let g = self.gif.panel.as_ref()?;
        let mut v = g.view(
            GifUi::amount(&self.gif.size, now),
            GifUi::amount(&self.gif.work, now),
        );
        if v.progress.is_none() {
            v.progress = self.gif.work_ghost;
        }
        if let Some((was, from)) = self.gif.dims_ghost {
            v.size_was = Some(was);
            v.size_was_opacity = from;
            v.dims_fade = GifUi::amount(&self.gif.dims, now);
        }
        if v.bytes.is_none()
            && !v.size_unknown
            && let Some(ghost) = self.gif.size_ghost
        {
            v.bytes = ghost;
            v.size_unknown = ghost.is_none();
        }
        Some(v)
    }

    /// The panel and the dialog placed again (a new size, a choice, work starting).
    pub(super) fn relayout_gif(&mut self) {
        if let Some(r) = self.gif_area() {
            self.parts.push(r);
        }
        let client = self.client_rect();
        self.gif.dialog = (self.gif.dialog_shown.shown() || self.gif.dialog.is_some())
            .then(|| gif_too_long_dialog(client, self.scale));
        if let Some(d) = self.gif.dialog.as_mut() {
            d.hover(self.pointer);
        }
        let Some(view) = self.gif_view(Instant::now()) else {
            self.gif.bar = None;
            return;
        };
        let anchor = match self.control_rect(ControlId::ClipGif) {
            Some(r) if self.trim.is_none() => r,
            _ => self.layout.bar,
        };
        let mut bar = crate::gif_panel::panel_bar(anchor, self.scale, &view, self.video.w);
        bar.hover(self.pointer);
        if let Some(id) = self.gif.pressed {
            mark_pressed(&mut bar, id);
        }
        self.gif.bar = Some(bar);
        if let Some(r) = self.gif_area() {
            self.parts.push(r);
        }
    }

    /// The size estimate for the width chosen, on a worker, unless it is made or being made.
    fn gif_estimate(&mut self) {
        let jobs = &mut self.jobs;
        let Some(g) = self.gif.panel.as_mut() else {
            return;
        };
        let Some(job) = g.wanted_estimate(|| {
            *jobs += 1;
            *jobs
        }) else {
            return;
        };
        let (src, range) = (self.path.clone(), g.range);
        let id = job.id;
        let spawned = self.spawn("facet-clip-gif-size", move || {
            let t0 = Instant::now();
            let cancel = Arc::clone(&job.cancel);
            let r = estimate_gif_sizes(&src, range, job.width, GIF_MAX_SECONDS, || {
                cancel.load(Ordering::Relaxed)
            });
            match &r {
                Ok(s) => info!(
                    ms = t0.elapsed().as_millis() as u64,
                    width = job.width,
                    high = s.high,
                    low = s.low,
                    "clip: GIF size estimated"
                ),
                Err(MediaError::Cancelled) => {}
                Err(e) => warn!(kind = e.category(), "clip: cannot estimate the GIF's size"),
            }
            Done::GifEstimated(id, r.ok())
        });
        if !spawned {
            self.gif_estimated(id, None, Instant::now());
        }
    }

    pub(super) fn gif_estimated(&mut self, id: u64, sizes: Option<GifSizes>, now: Instant) {
        let Some(g) = self.gif.panel.as_mut() else {
            return;
        };
        let width = g.estimating().filter(|j| j.id == id).map(|j| j.width);
        let (range, shown) = (g.range, g.estimated(id, sizes));
        if let (Some(w), Some(s)) = (width, sizes) {
            let key = (self.path.clone(), range, w);
            let cache = &mut self.gif.cache;
            cache.retain(|(p, r, cw, _)| (p, r, cw) != (&key.0, &key.1, &key.2));
            cache.push((key.0, key.1, key.2, s));
            if cache.len() > ESTIMATES_KEPT {
                cache.remove(0);
            }
        }
        if shown {
            // "…" turns into the size.
            self.gif.size_ghost = None;
            self.gif.size.set(true, now);
            if let Some(r) = self.gif_area() {
                self.parts.push(r);
            }
        }
    }

    /// A panel control pressed (a click, or Enter or Space on its focus).
    pub(super) fn gif_act(&mut self, id: ControlId, now: Instant) {
        match id {
            ControlId::GifContinue => self.gif_answer(true, now),
            ControlId::GifCancel => self.gif_answer(false, now),
            ControlId::GifHigh | ControlId::GifLow | ControlId::GifWidth(_) => {
                let Some(g) = self.gif.panel.as_mut().filter(|_| self.gif.shown.shown()) else {
                    return;
                };
                let before = g.size_settled().then(|| g.bytes());
                let dims_before = g.view(1.0, 1.0).size;
                let changed = match id {
                    ControlId::GifHigh => g.set_quality(snip_media::GifQuality::High),
                    ControlId::GifLow => g.set_quality(snip_media::GifQuality::Low),
                    ControlId::GifWidth(w) => g.set_width(w),
                    _ => false,
                };
                if !changed {
                    return;
                }
                remember(g.choice);
                let settled = g.size_settled();
                if let ControlId::GifWidth(w) = id {
                    self.gif.width_pill.set(width_index(w), now, self.animate);
                    // The new size cross-fades in over the old.
                    self.gif.width_changed(dims_before, now, self.animate);
                }
                if !settled {
                    // The size fades back into "…" until this width's estimate is there.
                    if before.is_some() {
                        self.gif.size_ghost = before;
                    }
                    self.gif.size.set(false, now);
                } else if !self.gif.size.shown() {
                    self.gif.size_ghost = None;
                    self.gif.size.set(true, now);
                }
                self.relayout_gif();
                self.sync_gif_radio_dots(now);
                self.gif_estimate();
            }
            ControlId::GifExport => self.gif_start(false, now),
            ControlId::GifCopy => self.gif_start(true, now),
            _ => {}
        }
    }

    /// Export (its Save dialog first) or Copy (`copying`), on a worker.
    fn gif_start(&mut self, copying: bool, now: Instant) {
        if !self.gif_open() || self.gif_working() {
            return;
        }
        self.jobs += 1;
        let id = self.jobs;
        let Some(g) = self.gif.panel.as_mut() else {
            return;
        };
        let cancel = g.start_work(id, copying);
        let (src, range, opts) = (self.path.clone(), g.range, g.options());
        let seams = self.gif.seams.clone();
        let guard = self.external.clone();
        let publish = copying.then(|| seams.request_copy());
        let owner = self.hwnd.0 as isize;
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        // Counted from here, so the helper does not end before a cancelled job has removed
        // its temporary file.
        let worker = TempWorker::new();
        let spawned = std::thread::Builder::new()
            .name("facet-clip-gif".into())
            .spawn(move || {
                let t0 = Instant::now();
                let told = |p: u8| {
                    let _ = tx.send(Done::GifProgress(id, p));
                    wake();
                };
                let end = if let Some(publish) = publish {
                    copy_gif(&src, range, opts, &seams, &cancel, &told, &publish)
                } else {
                    export_to_chosen(
                        &src,
                        range,
                        opts,
                        &seams,
                        (owner, guard.is_some()),
                        &cancel,
                        &told,
                    )
                };
                drop(guard);
                log_gif_end(t0, copying, &end);
                report_gif(end, |e| tx.send(Done::GifEnded(id, e)).is_ok());
                drop(worker);
                wake();
            });
        if let Err(e) = spawned {
            warn!("clip: no thread for the GIF: {e}");
            self.gif_ended(id, GifEnd::Failed, now);
            return;
        }
        if copying {
            self.gif_working_shows(now);
        }
    }

    /// The progress row takes the buttons' place.
    fn gif_working_shows(&mut self, now: Instant) {
        self.gif.work_ghost = None;
        self.gif.progress_chase.snap(0.0);
        self.gif.work.set(true, now);
        if self
            .focus
            .is_some_and(|f| matches!(f, ControlId::GifCopy | ControlId::GifExport))
        {
            self.focus = None;
        }
        self.relayout_gif();
        self.sync_gif_radio_dots(now);
    }

    pub(super) fn gif_progress(&mut self, id: u64, percent: u8, now: Instant) {
        let Some(g) = self.gif.panel.as_mut() else {
            return;
        };
        let first = g
            .work
            .as_ref()
            .is_some_and(|w| w.id == id && w.percent.is_none());
        if !g.work_progress(id, percent) {
            return;
        }
        if first {
            // Export's dialog has given its path: the work shows.
            self.gif_working_shows(now);
        } else if let Some(r) = self.gif_area() {
            self.parts.push(r);
        }
        self.gif
            .progress_chase
            .set(f32::from(percent.min(100)) / 100.0, now, self.animate);
    }

    pub(super) fn gif_ended(&mut self, id: u64, end: GifEnd, now: Instant) {
        let Some(work) = self.gif.panel.as_mut().and_then(|g| g.work_ended(id)) else {
            // Esc overtook the reply. A completed export belongs to the user.
            return;
        };
        let shown = work.percent.map(|p| (work.copying, p));
        match &end {
            GifEnd::Done(_) => self.failed_save = false,
            GifEnd::Failed if !work.copying => self.failed_save = true,
            _ => {}
        }
        match end {
            GifEnd::Done(_) | GifEnd::Copied(_) => {
                // The video's own words: saved for Export, copied for Copy.
                let said = if matches!(end, GifEnd::Copied(_)) {
                    crate::clip_window::COPIED
                } else {
                    crate::clip_window::SAVED
                };
                // The progress row glides to full as the panel closes.
                self.gif.work_ghost = Some((work.copying, 100));
                self.gif.progress_chase.set(1.0, now, self.animate);
                self.relayout_gif();
                self.close_gif(now);
                self.show_toast(ToastKind::Done, said);
                return;
            }
            GifEnd::Failed if work.copying => {
                self.show_toast(ToastKind::Problem, crate::clip_window::COPY_FAILED)
            }
            GifEnd::Failed => self.show_toast(ToastKind::Problem, GIF_FAILED),
            GifEnd::Newer => self.show_toast(ToastKind::Problem, NEWER_KEPT),
            GifEnd::Cancelled => {}
        }
        self.gif_work_goes(shown, now);
    }

    /// The work stopped (cancelled, failed, a newer copy kept): the progress row `shown` fades back into the
    /// buttons; the estimate goes on.
    fn gif_work_goes(&mut self, shown: Option<(bool, u8)>, now: Instant) {
        if shown.is_some() {
            self.gif.work_ghost = shown;
            self.gif.work.set(false, now);
        }
        self.relayout_gif();
        if self.gif_open() {
            self.gif_estimate();
        }
    }

    /// Esc asks a running job to stop before final placement or publication.
    fn gif_cancel_work(&mut self, now: Instant) {
        let shown = self
            .gif
            .panel
            .as_ref()
            .and_then(|g| g.work.as_ref())
            .and_then(|w| w.percent.map(|p| (w.copying, p)));
        if let Some(g) = self.gif.panel.as_mut()
            && g.cancel_work()
        {
            info!("clip: GIF cancelled");
            self.gif_work_goes(shown, now);
        }
    }

    // ---------- Keys and the mouse ----------

    /// A key while the panel or the dialog shows: `Some(taken)`, or `None` when they do not
    /// show. The dialog takes every key; the panel Esc (cancels work, else closes), Tab,
    /// Enter and Space, Ctrl+G and Ctrl+E, and leaves the rest to the window.
    pub(super) fn gif_key(
        &mut self,
        vk: u16,
        ctrl: bool,
        shift: bool,
        repeat: bool,
        now: Instant,
    ) -> Option<bool> {
        let asking = self.gif_asking();
        if !asking && !self.gif_open() {
            return None;
        }
        let bar = if asking {
            self.gif.dialog.as_ref()
        } else {
            self.gif.bar.as_ref()
        };
        if vk == VK_TAB.0 && !ctrl {
            let next = bar.map(|b| b.next_focus(self.focus, shift));
            self.set_focus(next);
            if asking {
                if let Some(r) = self.dialog_area() {
                    self.parts.push(r);
                }
            } else if let Some(r) = self.gif_area() {
                self.parts.push(r);
            }
            return Some(true);
        }
        // A held key does the panel's keys once; the window's (a held arrow) go on.
        let panel_key = asking || ctrl || [VK_ESCAPE.0, VK_RETURN.0, VK_SPACE.0].contains(&vk);
        if repeat && panel_key {
            return Some(true);
        }
        if vk == VK_ESCAPE.0 {
            if asking {
                self.gif_answer(false, now);
            } else if self.gif_working() {
                // Not in the moment before Export's dialog opens: the dialog decides then.
                if self.gif_view(now).is_some_and(|v| v.progress.is_some()) {
                    self.gif_cancel_work(now);
                }
            } else {
                self.close_gif(now);
            }
            return Some(true);
        }
        if (vk == VK_RETURN.0 || vk == VK_SPACE.0) && !ctrl {
            let focused = self
                .focus
                .filter(|f| bar.is_some_and(|b| b.controls.iter().any(|c| c.id == *f)));
            match focused {
                Some(id) => self.gif_act(id, now),
                // Continue is the dialog's default button.
                None if asking && vk == VK_RETURN.0 => self.gif_answer(true, now),
                None if asking => {}
                // Enter never applies a trim under the panel; Space plays as ever.
                None if vk == VK_RETURN.0 => {}
                None => return None,
            }
            return Some(true);
        }
        if ctrl && vk == VK_G {
            if !asking && !self.gif_working() {
                self.close_gif(now);
            }
            return Some(true);
        }
        // The dialog takes every key; trim mode does not start under the panel.
        (asking || (ctrl && vk == VK_E)).then_some(true)
    }

    /// The pointer over the panel or the dialog: their hover; true when nothing under them
    /// takes it.
    pub(super) fn gif_mouse_move(&mut self, p: Point, now: Instant) -> bool {
        if self.gif_asking() {
            if let Some(d) = self.gif.dialog.as_mut()
                && d.hover(Some(p))
                && let Some(r) = self.dialog_area()
            {
                self.parts.push(r);
            }
            self.rest_on(None, now);
            return true;
        }
        if !self.gif_open() {
            return false;
        }
        if let Some(b) = self.gif.bar.as_mut()
            && b.hover(Some(p))
            && let Some(r) = self.gif_area()
        {
            self.parts.push(r);
        }
        self.sync_gif_radio_dots(now);
        self.rest_on(None, now);
        true
    }

    /// The pointer left the window: no control of the panel or the dialog is hovered.
    pub(super) fn gif_mouse_left(&mut self, now: Instant) {
        if let Some(b) = self.gif.bar.as_mut()
            && b.hover(None)
            && let Some(r) = self.gif_area()
        {
            self.parts.push(r);
        }
        if let Some(d) = self.gif.dialog.as_mut()
            && d.hover(None)
            && let Some(r) = self.dialog_area()
        {
            self.parts.push(r);
        }
        self.sync_gif_radio_dots(now);
    }

    /// A press while the panel or the dialog shows; true when taken. Outside the panel it
    /// closes and the press does nothing else (light dismiss), unless work runs.
    pub(super) fn gif_left_down(&mut self, p: Point, now: Instant) -> bool {
        let asking = self.gif_asking();
        if !asking && !self.gif_open() {
            return false;
        }
        let bar = if asking {
            self.gif.dialog.as_mut()
        } else {
            self.gif.bar.as_mut()
        };
        let Some(bar) = bar else {
            return true;
        };
        if let Some(id) = bar.hit(p) {
            self.gif.pressed = Some(id);
            mark_pressed(bar, id);
            self.capture();
            if asking {
                if let Some(r) = self.dialog_area() {
                    self.parts.push(r);
                }
            } else {
                self.sync_gif_radio_dots(now);
                if let Some(r) = self.gif_area() {
                    self.parts.push(r);
                }
            }
            return true;
        }
        if !asking && !bar.rect.contains(p) && !self.gif_working() {
            self.close_gif(now);
        }
        true
    }

    /// The press let go; true when it was the panel's or the dialog's.
    pub(super) fn gif_left_up(&mut self, p: Point, now: Instant) -> bool {
        let Some(id) = self.gif.pressed.take() else {
            return false;
        };
        // SAFETY: plain call; releasing a capture we may not hold does nothing.
        let _ = unsafe { ReleaseCapture() };
        let asking = self.gif_asking();
        let bar = if asking {
            self.gif.dialog.as_ref()
        } else {
            self.gif.bar.as_ref()
        };
        let hit = bar.and_then(|b| b.hit(p));
        if asking && let Some(r) = self.dialog_area() {
            self.parts.push(r);
        }
        self.relayout_gif();
        self.sync_gif_radio_dots(now);
        if hit == Some(id) {
            self.gif_act(id, now);
        }
        true
    }

    // ---------- Frames and painting ----------

    /// Feeds the panel's and the dialog's controls into their button-blend trackers.
    pub(super) fn gif_update_anims(&mut self, now: Instant) {
        if let Some(bar) = &self.gif.bar {
            self.gif.panel_anims.update(bar, None, now);
        }
        if let Some(dialog) = &self.gif.dialog {
            self.gif.dialog_anims.update(dialog, None, now);
        }
    }

    /// The panel's motion: its area repaints while it moves and once after; a closed panel
    /// goes once it has faded out.
    pub(super) fn gif_frame(&mut self, now: Instant) {
        let running = self.gif.running(now, self.animate);
        let dialog_smoke_running = self.gif.dialog_shown.running(now);
        if running || self.gif.moved {
            if let Some(r) = self.gif_area() {
                self.parts.push(r);
            }
            if !dialog_smoke_running
                && (self.gif.dialog_anims.running(now)
                    || (self.gif.moved && self.gif.dialog.is_some()))
                && let Some(r) = self.dialog_area()
            {
                self.parts.push(r);
            }
        }
        if dialog_smoke_running || self.gif.dialog_smoke_moved {
            // Only the modal smoke fading in/out affects pixels outside the dialog box.
            self.whole = true;
        }
        self.gif.moved = running;
        self.gif.dialog_smoke_moved = dialog_smoke_running;
        if !self.gif.dialog_shown.shown() && !dialog_smoke_running {
            self.gif.dialog = None;
        }
        let closed = self.gif.panel.as_ref().is_some_and(|g| !g.asking)
            && !self.gif.shown.shown()
            && !self.gif.shown.running(now);
        if closed {
            self.drop_gif();
        } else if self.gif.size_ghost.is_some()
            && !self.gif.size.shown()
            && !self.gif.size.running(now)
        {
            self.gif.size_ghost = None;
        }
        if self.gif.dims_ghost.is_some() && !self.gif.dims.running(now) {
            self.gif.dims_ghost = None;
        }
        if self.gif.work_ghost.is_some() && !self.gif.work.shown() && !self.gif.work.running(now) {
            // The buttons are back.
            self.gif.work_ghost = None;
            self.relayout_gif();
        }
    }

    pub(super) fn paint_gif_panel(&self, p: &mut Painter<'_>, look: &ClipLook<'_>, now: Instant) {
        let (Some(bar), Some(view)) = (self.gif.bar.as_ref(), self.gif_view(now)) else {
            return;
        };
        let reveal = reveal_of(self.gif.shown.presence(), now);
        if reveal.is_some_and(|r| r <= 0.0) {
            return;
        }
        let mut m = self.gif.panel_anims.motion(now);
        self.gif.shown.set_motion(&mut m, now);
        let look = ClipLook {
            motion: &m,
            backdrop: &self.gif.backdrop,
            ..*look
        };
        let dots = [
            self.gif.radio_dots[0].at(now, self.animate),
            self.gif.radio_dots[1].at(now, self.animate),
        ];
        let pill = self.gif.width_pill.at(now, self.animate);
        let fill = self.gif.progress_chase.at(now, self.animate);
        view.paint_smooth(p, bar, &look, dots, pill, fill);
    }

    pub(super) fn paint_gif_dialog(&self, p: &mut Painter<'_>, look: &ClipLook<'_>, now: Instant) {
        let Some(bar) = self.gif.dialog.as_ref() else {
            return;
        };
        let m = self.gif.dialog_motion(now);
        if m.flyout_reveal.is_some_and(|r| r <= 0.0) {
            return;
        }
        let look = ClipLook {
            motion: &m,
            backdrop: &self.gif.dialog_backdrop,
            ..*look
        };
        paint_gif_too_long_dialog(p, bar, self.client_rect(), &look);
    }
}

/// Control `id` of `bar` looks pressed (a chosen one keeps its checked look).
fn mark_pressed(bar: &mut Bar, id: ControlId) {
    if let Some(c) = bar
        .controls
        .iter_mut()
        .find(|c| c.id == id && c.state != ControlState::Checked)
    {
        c.state = ControlState::Pressed;
    }
}

/// The quality's radio card.
fn quality_id(q: snip_media::GifQuality) -> ControlId {
    match q {
        snip_media::GifQuality::High => ControlId::GifHigh,
        snip_media::GifQuality::Low => ControlId::GifLow,
    }
}

/// Whether `id` is the GIF panel's or the dialog's.
fn is_gif_control(id: ControlId) -> bool {
    matches!(
        id,
        ControlId::GifHigh
            | ControlId::GifLow
            | ControlId::GifWidth(_)
            | ControlId::GifCopy
            | ControlId::GifExport
            | ControlId::GifContinue
            | ControlId::GifCancel
    )
}

/// Export: the Save dialog ("GIF", the clip's name, the recordings folder), then the GIF
/// into the path chosen. The first percent tells the window the dialog has closed.
fn export_to_chosen(
    src: &Path,
    range: Option<TrimRange>,
    opts: snip_media::GifOptions,
    seams: &GifSeams,
    (owner, external): (isize, bool),
    cancel: &AtomicBool,
    told: &dyn Fn(u8),
) -> GifEnd {
    let beside = || src.parent().map(Path::to_path_buf).unwrap_or_default();
    let folder = if external {
        beside()
    } else {
        snip_win::recordings_folder(&crate::link::settings().recording.folder)
            .unwrap_or_else(|_| beside())
    };
    // Cancelled before its dialog opens (Esc in that moment): no dialog.
    if cancel.load(Ordering::Relaxed) {
        return GifEnd::Cancelled;
    }
    let Some(to) = (seams.save_dialog)(owner, &gif_name(src), &folder) else {
        return GifEnd::Cancelled;
    };
    let Ok(target) = snip_media::Destination::checked(&to) else {
        return GifEnd::Failed;
    };
    if external && !separate_destination(src, &to) {
        return GifEnd::Failed;
    }
    told(0);
    write_gif(src, range, opts, target, cancel, told)
}

/// Copy to a fresh name in the data folder (the newest
/// [`COPIES_KEPT`] kept), then on the clipboard.
fn copy_gif(
    src: &Path,
    range: Option<TrimRange>,
    opts: snip_media::GifOptions,
    seams: &GifSeams,
    cancel: &AtomicBool,
    told: &dyn Fn(u8),
    publish: &Clipboard,
) -> GifEnd {
    if cancel.load(Ordering::Relaxed) {
        return GifEnd::Cancelled;
    }
    let Some(folder) = seams
        .copy_folder
        .clone()
        .or_else(|| crate::link::data_dir().map(|d| d.join(COPY_FOLDER)))
    else {
        warn!("clip: no data folder for the GIF");
        return GifEnd::Failed;
    };
    if let Err(e) = std::fs::create_dir_all(&folder) {
        warn!(code = e.raw_os_error(), "clip: cannot create GIF folder");
        return GifEnd::Failed;
    }
    copy_into(&folder, src, cancel, publish, |to| {
        let Ok(target) = snip_media::Destination::checked(to) else {
            return GifEnd::Failed;
        };
        write_gif(src, range, opts, target, cancel, told)
    })
}

fn copy_into(
    folder: &Path,
    src: &Path,
    cancel: &AtomicBool,
    publish: &Clipboard,
    write: impl FnOnce(&Path) -> GifEnd,
) -> GifEnd {
    // Keep in-flight candidates out of the GIF sweep, even across a clock change.
    let target = copy_path(folder, src);
    let Ok((stage, file)) =
        snip_media::reserve_temporary(|| super::temp_work::save_temp_path(&target))
    else {
        return GifEnd::Failed;
    };
    drop(file);
    let end = write(&stage);
    if !matches!(end, GifEnd::Done(_)) {
        let _ = std::fs::remove_file(stage);
        return end;
    }
    // Other clip windows may be publishing at the same time. Serialize placement,
    // publication and pruning, never encoding or work on the window thread.
    static PUBLISH: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = PUBLISH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let held = match crate::clip_file::hold(&stage) {
        Ok(file) => file,
        Err(e) => {
            warn!(code = e.raw_os_error(), "clip: cannot open GIF copy");
            let _ = std::fs::remove_file(stage);
            return GifEnd::Failed;
        }
    };
    match super::trimming::place_copy(&stage, folder, src, &gif_name(src), Path::exists) {
        Ok(to) => finish_copy(to, held, folder, cancel, publish),
        Err(e) => {
            warn!(code = e.raw_os_error(), "clip: cannot place GIF copy");
            let _ = crate::clip_file::remove_copy(&held, &stage);
            GifEnd::Failed
        }
    }
}

/// Only a successful publication retires older copies. On failure the previous
/// clipboard still points at its file, which may even be the oldest by timestamp.
fn finish_copy(
    to: PathBuf,
    held: std::fs::File,
    folder: &Path,
    cancel: &AtomicBool,
    clipboard: &Clipboard,
) -> GifEnd {
    if cancel.load(Ordering::Relaxed) {
        let _ = crate::clip_file::remove_copy(&held, &to);
        return GifEnd::Cancelled;
    }
    let Ok(pin) = crate::clip_file::pin(&held, &to) else {
        return GifEnd::Failed;
    };
    let result = clipboard(std::slice::from_ref(&to));
    drop(pin);
    after_publish(to, held, folder, result)
}

fn after_publish(
    to: PathBuf,
    held: std::fs::File,
    folder: &Path,
    result: Result<(), ClipError>,
) -> GifEnd {
    match result {
        // On the clipboard: no cancel takes it back from here.
        Ok(()) => {
            keep_newest(folder, COPIES_KEPT, &to);
            GifEnd::Copied(to)
        }
        Err(e) => {
            warn!("clip: cannot put the GIF on the clipboard: {e}");
            if e != ClipError::Unknown {
                let _ = crate::clip_file::remove_copy(&held, &to);
            }
            if e == ClipError::Newer {
                GifEnd::Newer
            } else {
                GifEnd::Failed
            }
        }
    }
}

/// The worker has already committed the export or published the copy. Neither late
/// cancellation nor a closed receiver can roll it back.
fn report_gif(end: GifEnd, send: impl FnOnce(GifEnd) -> bool) {
    if !send(end) {
        info!("clip: GIF finished after its window closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn a_cancelled_gif_never_starts_an_export_or_creates_the_copy_folder() {
        let dir = TestDir::new("gif-cancel");
        let src = dir.join("clip.mp4");
        let folder = dir.join("missing");
        let dest = folder.join("clip.gif");
        let cancel = AtomicBool::new(true);
        let opts = snip_media::GifOptions::default();
        let told = |_| panic!("started a cancelled job");
        let publish: Clipboard = Arc::new(|_| panic!("published a cancelled GIF"));
        let seams = GifSeams {
            copy_folder: Some(folder.clone()),
            ..GifSeams::default()
        };

        // If we try to write, even reserving a file for Export would fail.
        let export = write_gif(
            &src,
            None,
            opts,
            snip_media::Destination::checked(&dest).unwrap(),
            &cancel,
            &told,
        );
        assert_eq!(export, GifEnd::Cancelled);
        let copy = copy_gif(&src, None, opts, &seams, &cancel, &told, &publish);
        assert_eq!(copy, GifEnd::Cancelled);
        assert!(!folder.exists());
    }

    #[test]
    fn a_device_retry_keeps_gif_progress_and_still_checks_for_cancel() {
        let cancel = AtomicBool::new(false);
        let seen = std::cell::RefCell::new(Vec::new());
        let tell = |p| seen.borrow_mut().push(p);
        let feedback = gif_feedback(&cancel, &tell);
        for share in [0., 0.125, 0.25, 0., 0.125, 0.25, 0.5] {
            assert!(feedback(share));
        }
        assert_eq!(*seen.borrow(), [12, 25, 50]);
        cancel.store(true, Ordering::Relaxed);
        assert!(!feedback(0.125));
    }

    #[test]
    fn cancelling_while_the_last_percent_is_reported_prevents_placement() {
        let cancel = AtomicBool::new(false);
        let tell = |p| {
            if p == 100 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let feedback = gif_feedback(&cancel, &tell);
        assert!(feedback(0.99));
        assert!(!feedback(1.0));
        assert!(cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn gif_log_omits_export_and_copy_paths() {
        let path = PathBuf::from("private-sentinel.gif");
        let events = snip_win::run_log::events(|| {
            log_gif_end(Instant::now(), false, &GifEnd::Done(path.clone()));
            log_gif_end(Instant::now(), true, &GifEnd::Copied(path));
        });
        assert!(!events.contains("private-sentinel"));
        assert!(events.contains("exported") && events.contains("copied"));
    }

    /// Continue on the too-long dialog: the panel opens at once under the leaving dialog,
    /// as a flyout replaced by another does, rather than after its 83 ms fade.
    /// At the next frame the dialog still fades out and the panel shows.
    #[test]
    fn the_panel_shows_in_the_frame_after_the_dialog_begins_to_leave() {
        let t0 = Instant::now();
        let mut g = GifUi::new(true);
        g.dialog_shown.set(true, t0);
        let left = t0 + std::time::Duration::from_millis(500);
        g.dialog_continues(left);
        let next = left + std::time::Duration::from_millis(4);
        assert!(g.dialog_shown.running(next), "the dialog still leaves");
        assert!(!g.dialog_shown.shown());
        assert!(g.shown.shown());
        assert!(
            GifUi::amount(g.shown.presence(), next) > 0.0,
            "the panel shows"
        );
    }

    /// A second width chosen mid-fade: the size more visible on screen stays as the ghost at
    /// the opacity it had, rather than the one fading in snapping to full and the new
    /// fade starting from nothing.
    #[test]
    fn a_second_width_mid_fade_fades_on_from_what_is_on_screen() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + std::time::Duration::from_millis(n);
        let (a, b) = (Size { w: 480, h: 270 }, Size { w: 640, h: 360 });
        let mut g = GifUi::new(true);
        g.width_changed(a, t0, true);
        assert_eq!(g.dims_ghost_at(t0), Some((a, 1.0)));
        // Early in the fade: `a` is still the more visible; it stays, as faded as it was.
        let early = ms(30);
        let (was, before) = g.dims_ghost_at(early).unwrap();
        assert!(was == a && before > 0.5 && before < 1.0, "{before}");
        g.width_changed(b, early, true);
        let (was, after) = g.dims_ghost_at(early).unwrap();
        assert_eq!(was, a);
        assert!((after - before).abs() < 1e-4, "{before} -> {after}");
        // Late in that fade: `c`, fading in over `a`, is the more visible; a third width
        // makes it the ghost at the opacity it had, not at full.
        let (c, late) = (Size { w: 800, h: 450 }, ms(30 + 110));
        let c_shown = GifUi::amount(&g.dims, late);
        assert!(c_shown > 0.5 && c_shown < 1.0, "{c_shown}");
        g.width_changed(c, late, true);
        let (was, after) = g.dims_ghost_at(late).unwrap();
        assert_eq!(was, c);
        assert!((after - c_shown).abs() < 1e-4, "{c_shown} -> {after}");
    }

    /// The too-long dialog closes as WinUI's ContentDialog: its `DialogHidden` transition
    /// (microsoft-ui-xaml, `ContentDialog_themeresources.xaml`) plays Opacity 1 to 0 linear
    /// over `ControlFasterAnimationDuration` (83 ms) and ScaleX/ScaleY 1.0 to 1.05 over
    /// `ControlFastAnimationDuration` (167 ms) on `ControlFastOutSlowInKeySpline`
    /// (0, 0, 0, 1), the decelerate curve, so the scale grows back quickly at first. Halfway
    /// through the fade both go on from open, one way; faded out it is gone.
    #[test]
    fn the_dialog_closes_fading_evenly_while_its_scale_decelerates() {
        let t0 = Instant::now();
        let mut g = GifUi::new(true);
        g.dialog_shown.set(true, t0);
        let left = t0 + std::time::Duration::from_millis(500);
        g.dialog_shown.set(false, left);
        let m = g.dialog_motion(left + std::time::Duration::from_micros(41_500));
        let (opacity, scale) = (m.flyout_reveal, m.flyout_slide);
        assert!(
            opacity.is_some_and(|o| (o - 0.5).abs() < 0.01),
            "{opacity:?}"
        );
        let want = 1.0 - snip_render::decelerate(41.5 / 167.0);
        assert!(
            scale.is_some_and(|s| (s - want).abs() < 1e-3),
            "{scale:?}, not {want}"
        );
        let (mut last, mut faded) = (1.0_f32, 1.0_f32);
        for n in 0..=20_u32 {
            let at = left + std::time::Duration::from_nanos(1_000_000_000 / 240) * n;
            let m = g.dialog_motion(at);
            let (o, s) = (m.flyout_reveal.unwrap(), m.flyout_slide.unwrap());
            assert!(o <= faded && s <= last, "frame {n}: {o} {s}");
            (faded, last) = (o, s);
        }
        assert_eq!(faded, 0.0, "gone once faded out");
    }

    #[test]
    fn a_second_gif_copy_cannot_be_overtaken_by_an_older_request() {
        let newer = Arc::new(AtomicBool::new(false));
        let clock = newer.clone();
        let seams = GifSeams {
            clipboard: Arc::new(move || {
                let ticket = clock.load(Ordering::Relaxed);
                let current = clock.clone();
                Arc::new(move |_| {
                    if ticket == current.load(Ordering::Relaxed) {
                        Ok(())
                    } else {
                        Err(ClipError::Newer)
                    }
                })
            }),
            ..GifSeams::default()
        };
        let publish = seams.request_copy();
        newer.store(true, Ordering::Relaxed);
        assert_eq!(publish(&[]), Err(ClipError::Newer));
    }

    #[test]
    fn a_full_length_gif_name_still_leaves_room_for_a_second_copy() -> std::io::Result<()> {
        let dir = TestDir::new("gif-name");
        let src = dir.join(format!("{}.mp4", "x".repeat(251)));
        let first = copy_path(&dir, &src);
        std::fs::write(&first, b"first")?;
        let publish: Clipboard = Arc::new(|_| Ok(()));
        let end = copy_into(&dir, &src, &AtomicBool::new(false), &publish, |to| {
            assert!(std::fs::write(to, b"second").is_ok());
            GifEnd::Done(to.to_owned())
        });
        let GifEnd::Copied(second) = end else {
            return Err(std::io::Error::other("could not number the second GIF"));
        };
        assert!(second.to_string_lossy().ends_with(" (2).gif"));
        assert_eq!(std::fs::read(first)?, b"first");
        assert_eq!(std::fs::read(second)?, b"second");
        Ok(())
    }

    #[test]
    fn a_second_gif_copy_does_not_break_the_previous_paste() -> std::io::Result<()> {
        let dir = TestDir::new("gif-repeat");
        let src = dir.join("clip.mp4");
        let first = copy_path(&dir, &src);
        std::fs::write(&first, b"first")?;
        let publish: Clipboard = Arc::new(|_| Err(ClipError::Busy));
        let result = copy_into(&dir, &src, &AtomicBool::new(true), &publish, |_| {
            GifEnd::Cancelled
        });
        assert_eq!(result, GifEnd::Cancelled);
        assert_eq!(std::fs::read(&first)?, b"first");
        for i in 0..COPIES_KEPT {
            std::fs::write(dir.join(format!("older{i}.gif")), b"keep")?;
        }
        let failed = copy_into(&dir, &src, &AtomicBool::new(false), &publish, |to| {
            assert_ne!(to, first);
            assert!(std::fs::write(to, b"second").is_ok());
            GifEnd::Done(to.to_owned())
        });
        assert_eq!(failed, GifEnd::Failed);
        assert_eq!(std::fs::read(&first)?, b"first");
        assert_eq!(std::fs::read_dir(&dir)?.count(), COPIES_KEPT + 1);
        let copied: Clipboard = Arc::new(|_| Ok(()));
        let end = copy_into(&dir, &src, &AtomicBool::new(false), &copied, |to| {
            assert!(std::fs::write(to, b"third").is_ok());
            GifEnd::Done(to.to_owned())
        });
        let next = dir.join("clip (2).gif");
        assert_eq!(end, GifEnd::Copied(next.clone()));
        assert_eq!(std::fs::read(next)?, b"third");
        assert_eq!(std::fs::read_dir(&dir)?.count(), COPIES_KEPT);
        Ok(())
    }

    /// A GIF that did not go on the clipboard is removed; that something newer stays there
    /// is no failure.
    #[test]
    fn a_gif_overtaken_by_a_newer_copy_did_not_fail() {
        let dir = TestDir::new("gif-newer");
        let to = dir.join("g.gif");
        let ended = |e: ClipError| {
            assert!(std::fs::write(&to, b"GIF89a").is_ok());
            let clipboard: Clipboard = Arc::new(move |_: &[PathBuf]| Err(e));
            let end = finish_copy(
                to.clone(),
                crate::clip_file::hold(&to).unwrap(),
                &dir,
                &AtomicBool::new(false),
                &clipboard,
            );
            (end, to.exists())
        };
        let ends = [ClipError::Newer, ClipError::Busy, ClipError::Unknown].map(ended);
        // Unknown: it may still land on the clipboard, so its file stays.
        assert_eq!(
            ends,
            [
                (GifEnd::Newer, false),
                (GifEnd::Failed, false),
                (GifEnd::Failed, true)
            ]
        );
    }

    /// A replacement may take the name while publication is in progress.
    #[test]
    fn a_successful_gif_copy_never_publishes_a_replacement() {
        let dir = TestDir::new("accept-replaced-gif");
        let path = dir.join("posted.gif");
        let moved = dir.join("kept.gif");
        std::fs::write(&path, b"GIF89a old").unwrap();
        let held = crate::clip_file::hold(&path).unwrap();
        match std::fs::rename(&path, &moved) {
            Ok(()) => std::fs::write(&path, b"GIF89a new").unwrap(),
            Err(e) => assert_eq!(e.raw_os_error(), Some(32)),
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let publish: Clipboard = Arc::new(move |paths| {
            tx.send(std::fs::read(&paths[0]).unwrap()).unwrap();
            Ok(())
        });
        let _ = finish_copy(path.clone(), held, &dir, &AtomicBool::new(false), &publish);
        if moved.exists() {
            assert_eq!(std::fs::read(moved).unwrap(), b"GIF89a old");
            assert_eq!(std::fs::read(path).unwrap(), b"GIF89a new");
        }
        assert!(
            rx.try_recv()
                .ok()
                .is_none_or(|bytes| bytes == b"GIF89a old")
        );
    }

    #[test]
    fn a_gif_publish_holds_the_name_until_the_publisher_returns() {
        let dir = TestDir::new("gif-held");
        for (error, want) in [
            (ClipError::Busy, GifEnd::Failed),
            (ClipError::Newer, GifEnd::Newer),
        ] {
            let path = dir.join("pending.gif");
            let moved = dir.join("moved.gif");
            std::fs::write(&path, b"GIF89a").unwrap();
            let held = crate::clip_file::hold(&path).unwrap();
            let target = moved.clone();
            let publish: Clipboard = Arc::new(move |paths| {
                assert_eq!(
                    std::fs::rename(&paths[0], &target)
                        .unwrap_err()
                        .raw_os_error(),
                    Some(32)
                );
                assert_eq!(std::fs::read(&paths[0]).unwrap(), b"GIF89a");
                Err(error)
            });
            let end = finish_copy(path.clone(), held, &dir, &AtomicBool::new(false), &publish);
            assert_eq!(end, want);
            assert!(!path.exists() && !moved.exists());
        }
    }

    #[test]
    fn refusing_a_gif_copy_does_not_remove_a_replacement() {
        let dir = TestDir::new("gif-replacement");
        for (i, error) in [ClipError::Busy, ClipError::Newer].into_iter().enumerate() {
            let path = dir.join(format!("pending{i}.gif"));
            let moved = dir.join(format!("moved{i}.gif"));
            std::fs::write(&path, b"GIF89a").unwrap();
            let held = crate::clip_file::hold(&path).unwrap();
            // After a refusal the guard must close before cleanup can delete the copy.
            std::fs::rename(&path, &moved).unwrap();
            std::fs::write(&path, b"mine!!").unwrap();
            let end = after_publish(path.clone(), held, &dir, Err(error));
            let want = if error == ClipError::Newer {
                GifEnd::Newer
            } else {
                GifEnd::Failed
            };
            assert_eq!(end, want);
            assert_eq!(std::fs::read(path).unwrap(), b"mine!!");
            assert_eq!(std::fs::read(moved).unwrap(), b"GIF89a");
        }
    }

    /// Cancel stops a private copy. Once exported or published, the file must survive
    /// both a late cancel and a closed receiver.
    #[test]
    fn a_late_cancel_keeps_a_finished_gif() {
        let dir = TestDir::new("gif-report");
        // Each file a second newer than the one before: written within the clock's
        // resolution, they would tie, and the pruning could take the newest.
        let base = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let gif = |n: u32| {
            let p = dir.join(format!("g{n}.gif"));
            let _ = std::fs::write(&p, b"GIF89a");
            if let Ok(f) = std::fs::File::options().write(true).open(&p) {
                let _ = f.set_modified(base + std::time::Duration::from_secs(u64::from(n)));
            }
            p
        };
        let older: Vec<PathBuf> = (1..=4).map(gif).collect();
        let copied = gif(5);
        let touched = Arc::new(AtomicBool::new(false));
        let t = Arc::clone(&touched);
        let clipboard: Clipboard = Arc::new(move |_: &[PathBuf]| {
            t.store(true, Ordering::Relaxed);
            Ok(())
        });
        let yes = AtomicBool::new(true);
        let copy_end = finish_copy(
            copied.clone(),
            crate::clip_file::hold(&copied).unwrap(),
            &dir,
            &yes,
            &clipboard,
        );
        let after_copy = (
            touched.load(Ordering::Relaxed),
            copied.exists(),
            older.iter().all(|p| p.exists()),
        );

        let (late, gone, taken) = (gif(6), gif(7), gif(8));
        let mut sent = Vec::new();
        // Esc after placement is no longer an input to delivery. A user can even replace
        // the file before the result gets there.
        assert!(std::fs::write(&gone, b"replacement").is_ok());
        report_gif(GifEnd::Done(late.clone()), |e| {
            sent.push(e);
            true
        });
        report_gif(GifEnd::Done(gone.clone()), |_| false);
        report_gif(GifEnd::Done(taken.clone()), |e| {
            sent.push(e);
            true
        });
        let exist = [late.exists(), gone.exists(), taken.exists()];
        assert_eq!(
            std::fs::read(&gone).ok().as_deref(),
            Some(&b"replacement"[..])
        );

        // The cancel lands just after the clipboard call succeeded.
        let on_clipboard = gif(9);
        let late_cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&late_cancel);
        let clipboard: Clipboard = Arc::new(move |_: &[PathBuf]| {
            flag.store(true, Ordering::Relaxed);
            Ok(())
        });
        let copied_end = finish_copy(
            on_clipboard.clone(),
            crate::clip_file::hold(&on_clipboard).unwrap(),
            &dir,
            &late_cancel,
            &clipboard,
        );
        let mut copied_sent = Vec::new();
        report_gif(copied_end.clone(), |e| {
            copied_sent.push(e);
            true
        });
        // Its window closed meanwhile: no one takes the end.
        report_gif(copied_end, |_| false);
        let kept = on_clipboard.exists();

        assert_eq!(copy_end, GifEnd::Cancelled);
        assert_eq!(after_copy, (false, false, true));
        assert_eq!(exist, [true, true, true]);
        assert_eq!(sent, [GifEnd::Done(late), GifEnd::Done(taken)]);
        assert!(
            copied_sent
                .iter()
                .all(|e| !matches!(e, GifEnd::Cancelled | GifEnd::Failed)),
            "{copied_sent:?}"
        );
        assert!(kept, "the file on the clipboard was removed");
    }

    /// Ctrl+G or Create GIF pressed while the clip is still opening (stand-in after Stop,
    /// slow open, remuxing) is remembered and opens as soon as loading finishes; a second
    /// press or Esc takes it back; a failed open or blocked state drops it.
    #[test]
    fn early_ctrl_g_while_opening_opens_once_loaded() {
        let mut g = GifUi::new(true);
        // Ctrl+G while opening: waits now, opens from keyboard once loaded.
        assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
        assert_eq!(g.finish_load(true, false), Some(true));
        // Consumed once.
        assert_eq!(g.finish_load(true, false), None);

        // A second press before load finishes toggles it off.
        assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
        assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
        assert_eq!(g.finish_load(true, false), None);

        // Mouse click remembers `from_keys = false`.
        assert_eq!(g.request_open(false, true, false, false), GifRequest::Wait);
        assert_eq!(g.finish_load(true, false), Some(false));

        // Esc / close cancels a pending request.
        assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
        assert!(g.cancel_queued());
        assert!(!g.cancel_queued());
        assert_eq!(g.finish_load(true, false), None);

        // Failed open clears the queue instead of opening on a later load.
        assert_eq!(g.request_open(false, true, false, true), GifRequest::Wait);
        assert_eq!(g.finish_load(false, false), None);
        assert_eq!(g.finish_load(true, false), None);

        // Already failed (neither ready nor opening) or blocked: never queues.
        assert_eq!(g.request_open(false, false, false, true), GifRequest::Wait);
        assert_eq!(g.finish_load(true, false), None);
        assert_eq!(g.request_open(false, true, true, true), GifRequest::Wait);
        assert_eq!(g.finish_load(true, false), None);

        // Ready immediately opens now.
        assert_eq!(
            g.request_open(true, false, false, true),
            GifRequest::Open(true)
        );
    }
}
