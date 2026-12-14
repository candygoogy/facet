//! How evenly the overlay's animation frames came: counted per opening and logged once its
//! entrance animation ends, so a run's log shows the pacing on the display. A drag of
//! the selection is counted the same way, with what each of its frames cost, and with the
//! refreshes its frames showed on, from the swap chains' frame statistics ([`RefreshTally`]).

use std::time::{Duration, Instant};

use snip_render::SwapSample;
use tracing::info;

use crate::compositor_stats::CompositorSample;
use crate::turn_watch::Activity;

/// The frames presented on one window, as they come.
#[derive(Debug, Clone, Default)]
pub(crate) struct FramePacing {
    first: Option<Instant>,
    last: Option<Instant>,
    frames: u32,
    longest_gap: Duration,
}

/// What [`FramePacing`] saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PacingSummary {
    pub frames: u32,
    /// From the first frame to the last.
    pub span: Duration,
    /// The longest time between two frames in a row.
    pub longest_gap: Duration,
}

impl FramePacing {
    /// Counts a frame presented at `at`. A time before the previous frame counts as no gap.
    pub(crate) fn record(&mut self, at: Instant) {
        if let Some(last) = self.last {
            self.longest_gap = self.longest_gap.max(at.saturating_duration_since(last));
        }
        self.first.get_or_insert(at);
        self.last = Some(at);
        self.frames = self.frames.saturating_add(1);
    }

    /// The frames so far; `None` before the first.
    pub(crate) fn summary(&self) -> Option<PacingSummary> {
        let (first, last) = (self.first?, self.last?);
        Some(PacingSummary {
            frames: self.frames,
            span: last.saturating_duration_since(first),
            longest_gap: self.longest_gap,
        })
    }
}

/// Logs how evenly the entrance of the toast or the corner card (`what`) came, as the
/// overlay logs its own (`overlay animation`).
pub(crate) fn log_entrance(what: &'static str, pacing: &FramePacing) {
    if let Some(s) = pacing.summary() {
        info!(
            what,
            frames = s.frames,
            ms = s.span.as_secs_f64() * 1000.0,
            longest_gap_ms = s.longest_gap.as_secs_f64() * 1000.0,
            "transient animation"
        );
    }
}

/// [`log_entrance`] for an entrance whose frames came at `frames` (the toast's,
/// `snip_render::window::Toast::entrance_frames`).
pub(crate) fn log_entrance_frames(what: &'static str, frames: &[Instant]) {
    let mut pacing = FramePacing::default();
    for &at in frames {
        pacing.record(at);
    }
    log_entrance(what, &pacing);
}

/// Timing of the frame that started a fade (the overlay's first visible presentation),
/// kept separately from any repaints that happen later during the fade ([`FadeGap`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FirstPresentation {
    /// From `show` start to the first presentation's painting; `None` when unknown.
    pub since_show: Option<Duration>,
    /// Painting, present call, and commit durations.
    pub times: FrameTimes,
    /// Total busy time from paint start to commit end (includes `unveil_wait`).
    pub busy: Duration,
    /// QPC timestamp when painting began.
    pub paint_qpc: i64,
    /// QPC timestamp when commit completed.
    pub commit_qpc: i64,
    /// Swap-chain `PresentCount` for this first presentation (`GetLastPresentCount`).
    pub present_id: Option<u32>,
    /// DXGI `SyncQPCTime` when `present_id` reached the display, observed later off the
    /// hot path ([`FadeFrames::observe_first_sync`]).
    pub sync_qpc: Option<i64>,
}

impl FirstPresentation {
    /// Milliseconds from first-frame paint start to DXGI `SyncQPCTime`, if observed.
    pub(crate) fn paint_to_sync_ms(&self, freq: i64) -> Option<f64> {
        let sync = self.sync_qpc?;
        (freq > 0 && sync >= self.paint_qpc)
            .then(|| (sync - self.paint_qpc) as f64 * 1000.0 / freq as f64)
    }

    /// Milliseconds from first-frame commit completion to DXGI `SyncQPCTime`, if observed.
    pub(crate) fn commit_to_sync_ms(&self, freq: i64) -> Option<f64> {
        let sync = self.sync_qpc?;
        (freq > 0 && sync >= self.commit_qpc)
            .then(|| (sync - self.commit_qpc) as f64 * 1000.0 / freq as f64)
    }
}

/// The frames the overlay painted on the bar's window while the compositor faded its dim
/// in or out ([`FramePacing`], as logged since the first such counts), with the first
/// presentation's own timing ([`FirstPresentation`]), what made up the longest gap between
/// two repaints and the gap after the frame that started the fade (not counted in
/// [`FramePacing`]), and the display's refreshes those frames showed on.
#[derive(Debug, Clone, Default)]
pub(crate) struct FadeFrames {
    pacing: FramePacing,
    /// When the overlay's show began, for [`FadeGap::since_show`] and
    /// [`FirstPresentation::since_show`].
    shown: Option<Instant>,
    /// The first presentation that started the fade, separate from subsequent repaints.
    first_present: Option<FirstPresentation>,
    /// The last frame, counted or the fade's first.
    last: Option<FrameMark>,
    counted: u32,
    first_gap: Option<FadeGap>,
    worst: Option<FadeGap>,
    refreshes: RefreshTally,
}

/// One frame of a fade, as [`FadeFrames`] keeps it.
#[derive(Debug, Clone, Copy)]
struct FrameMark {
    /// The start of its turn's painting.
    at: Instant,
    times: FrameTimes,
    /// From `at` to the end of its commit.
    busy: Duration,
}

/// What made up one gap between two frames of a fade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FadeGap {
    /// The frame that closed it: 1 the first after the one that started the fade.
    pub index: u32,
    /// From the show's start to that frame's painting; `None` when the show is unknown.
    pub since_show: Option<Duration>,
    pub gap: GapBreakdown,
    /// The previous frame, from its painting to the end of its commit (inside the gap).
    pub prev_busy: Duration,
    /// What the UI thread did after the previous frame ([`crate::turn_watch`]).
    pub activity: Activity,
    /// Whether this repaint changed the window/zone highlight (e.g. zones dwell firing).
    pub highlight: bool,
}

impl FadeGap {
    /// The gap's time left after the previous frame's work, the loop's wait, the overlay's
    /// messages and Core's drain: other windows' messages and frames, the loop itself.
    pub(crate) fn other(&self) -> Duration {
        self.gap
            .gap
            .saturating_sub(self.prev_busy)
            .saturating_sub(self.activity.waited)
            .saturating_sub(self.activity.procs)
            .saturating_sub(self.activity.drain)
    }
}

impl FadeFrames {
    /// The frames of an entrance whose show began at `shown`.
    pub(crate) fn shown_at(shown: Instant) -> FadeFrames {
        FadeFrames {
            shown: Some(shown),
            ..FadeFrames::default()
        }
    }

    /// The frame that started the fade, painted from `at` with `times`, its commit ending
    /// `busy` after `at`; `sample` its swap chain's statistics after it. Not counted.
    #[allow(
        clippy::too_many_arguments,
        reason = "internal fade-start timing record"
    )]
    pub(crate) fn started(
        &mut self,
        at: Instant,
        times: FrameTimes,
        busy: Duration,
        sample: Option<SwapSample>,
        paint_qpc: i64,
        commit_qpc: i64,
        present_id: Option<u32>,
    ) {
        self.first_present = Some(FirstPresentation {
            since_show: self.shown.map(|s| at.saturating_duration_since(s)),
            times,
            busy,
            paint_qpc,
            commit_qpc,
            present_id,
            sync_qpc: None,
        });
        self.last = Some(FrameMark { at, times, busy });
        self.refreshes.push(sample);
        self.observe_first_sync(sample);
    }

    /// Records DXGI's `SyncQPCTime` for the first presentation once `sample` reports its
    /// `present_id`. Safe to call off the hot path (e.g. when the entrance finishes).
    pub(crate) fn observe_first_sync(&mut self, sample: Option<SwapSample>) {
        let (Some(fp), Some(s)) = (&mut self.first_present, sample) else {
            return;
        };
        if fp.sync_qpc.is_none()
            && fp.present_id == Some(s.present_count)
            && s.sync_qpc >= fp.paint_qpc
        {
            fp.sync_qpc = Some(s.sync_qpc);
        }
    }

    /// Samples DXGI's frame statistics off the hot path to fill the first presentation's
    /// `sync_qpc`. On a swap chain's very first `GetFrameStatistics` call DXGI returns
    /// `DXGI_ERROR_FRAME_STATISTICS_DISJOINT` (`None`) to establish its baseline, so retry
    /// once immediately when `sample()` returns `None`.
    pub(crate) fn sample_first_sync(&mut self, mut sample: impl FnMut() -> Option<SwapSample>) {
        if self
            .first_present
            .as_ref()
            .is_none_or(|fp| fp.sync_qpc.is_some())
        {
            return;
        }
        let s = sample().or_else(sample);
        self.observe_first_sync(s);
    }

    /// Counts a frame painted during the fade, as [`FadeFrames::started`], with what the UI
    /// thread did since the frame before (`activity`) and whether it changed a highlight.
    pub(crate) fn record(
        &mut self,
        at: Instant,
        times: FrameTimes,
        busy: Duration,
        activity: Activity,
        sample: Option<SwapSample>,
        highlight: bool,
    ) {
        let first = self.counted == 0;
        self.counted = self.counted.saturating_add(1);
        self.pacing.record(at);
        self.refreshes.push(sample);
        self.observe_first_sync(sample);
        if let Some(prev) = self.last {
            let gap = FadeGap {
                index: self.counted,
                since_show: self.shown.map(|s| at.saturating_duration_since(s)),
                gap: GapBreakdown::between(prev.at, &prev.times, at, &times),
                prev_busy: prev.busy,
                activity,
                highlight,
            };
            if first {
                self.first_gap = Some(gap);
            } else if self.worst.is_none_or(|w| gap.gap.gap > w.gap.gap) {
                self.worst = Some(gap);
            }
        }
        self.last = Some(FrameMark { at, times, busy });
    }

    /// The first presentation that started the fade, separate from subsequent repaints.
    pub(crate) fn first_present(&self) -> Option<FirstPresentation> {
        self.first_present
    }

    /// The counted frames so far; `None` before the first.
    pub(crate) fn summary(&self) -> Option<PacingSummary> {
        self.pacing.summary()
    }

    /// The longest gap between two counted frames (`longest_gap` of [`FadeFrames::summary`]).
    pub(crate) fn worst_gap(&self) -> Option<FadeGap> {
        self.worst
    }

    /// The gap from the frame that started the fade to the first counted.
    pub(crate) fn first_gap(&self) -> Option<FadeGap> {
        self.first_gap
    }

    /// The refreshes the frames showed on, from their swap chain's statistics.
    pub(crate) fn refreshes(&self) -> RefreshCount {
        self.refreshes.count()
    }
}

/// The frames presented during one drag of the selection (button down to up), with what
/// each cost to paint and how much of its window it changed.
#[derive(Debug, Clone, Default)]
pub(crate) struct DragFrames {
    pacing: FramePacing,
    /// Time to build and submit each frame, painting to present, in milliseconds.
    paint_ms: Vec<f64>,
    /// The pixels each frame presented as changed.
    dirty_px: Vec<u64>,
    /// The last frame recorded with its times ([`DragFrames::record_timed`]), when it was.
    last_times: Option<(Instant, FrameTimes)>,
    /// What made up the longest gap between two frames recorded with their times.
    worst_gap: Option<GapBreakdown>,
    /// The refreshes each window's frames showed on, by window.
    refreshes: Vec<RefreshTally>,
    /// The loop's looks at the pointer since the last frame that found it where the
    /// selection already was ([`DragFrames::pointer_still`]), and when the last was.
    still_looks: u32,
    last_still: Option<Instant>,
    /// How the frames reached the screen, sampled after each present of the drag.
    modes: PresentModes,
    /// The frames that waited until just past a refresh ([`crate::vblank_guard`]).
    vblank_waits: u32,
    /// The frames a move presented without waiting for the frame signal, on a display in
    /// variable refresh ([`crate::vblank_guard::VblankClock::input_frame_due`]).
    vrr_frames: u32,
    /// The compositor's and the display's counts when the drag started
    /// ([`DragFrames::starting`]).
    pub(crate) compositor_start: Option<CompositorSample>,
}

/// How a swap chain's frames reached the screen, as Windows told after each present of a
/// drag (`IDXGISwapChainMedia::GetFrameStatisticsMedia`'s `CompositionMode`,
/// [`snip_render::Target::presentation_mode`]): by the desktop compositor (`composed`), on
/// their own (`overlay`: independent flip or a hardware overlay plane), `none`, `failed`
/// (any other value), or `unknown` (Windows could not say); `last` the last sample's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PresentModes {
    pub composed: u32,
    pub overlay: u32,
    pub none: u32,
    pub failed: u32,
    pub unknown: u32,
    pub last: Option<&'static str>,
}

impl PresentModes {
    /// Counts one sample, a name of [`snip_render::Target::presentation_mode`].
    pub(crate) fn record(&mut self, mode: Option<&'static str>) {
        let n = match mode {
            Some("composed") => &mut self.composed,
            Some("overlay") => &mut self.overlay,
            Some("none") => &mut self.none,
            Some(_) => &mut self.failed,
            None => &mut self.unknown,
        };
        *n = n.saturating_add(1);
        self.last = mode;
    }
}

/// How one frame of a drag came, for the breakdown of the longest gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameTimes {
    /// When the loop saw the frame signal the frame went out on; `None` when unknown.
    pub signal: Option<Instant>,
    /// The messages handled on the loop's turn before the frame was painted, and how long
    /// they took.
    pub messages: u32,
    pub handling: Duration,
    /// From the start of painting to the present call.
    pub paint: Duration,
    /// The present call itself.
    pub present: Duration,
    /// The commit of the dim's bands after the present.
    pub commit: Duration,
}

/// What made up the longest gap between two frames of a drag (each recorded at the start
/// of its painting): the gap is the signal-to-signal gap plus this frame's wait from its
/// signal to its painting, less the previous frame's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GapBreakdown {
    pub gap: Duration,
    /// From the previous frame's signal to this frame's, as the loop saw them.
    pub signal_gap: Option<Duration>,
    /// From this frame's signal to the start of its painting.
    pub wait: Option<Duration>,
    /// The same for the previous frame.
    pub prev_wait: Option<Duration>,
    /// Of `wait`: the messages handled before painting, and how long they took.
    pub messages: u32,
    pub handling: Duration,
    /// This frame's painting, present call and commit.
    pub paint: Duration,
    pub present: Duration,
    pub commit: Duration,
    /// The previous frame's present call and commit, which ran inside the gap.
    pub prev_present: Duration,
    /// The loop's looks at the pointer inside the gap that found it unmoved, and from the
    /// last of them to this frame's painting (`None`: no look). Many looks up to just
    /// before the frame: the pointer stood still. None at all: nothing looked, the loop
    /// stalled (or its frame waits timed out).
    pub still_looks: u32,
    pub since_still: Option<Duration>,
}

impl GapBreakdown {
    /// The gap between a frame at `prev_at` with `prev` times and the next at `at` with
    /// `times`.
    fn between(prev_at: Instant, prev: &FrameTimes, at: Instant, times: &FrameTimes) -> Self {
        let wait = |at: Instant, t: &FrameTimes| t.signal.map(|s| at.saturating_duration_since(s));
        GapBreakdown {
            gap: at.saturating_duration_since(prev_at),
            signal_gap: times
                .signal
                .zip(prev.signal)
                .map(|(s, p)| s.saturating_duration_since(p)),
            wait: wait(at, times),
            prev_wait: wait(prev_at, prev),
            messages: times.messages,
            handling: times.handling,
            paint: times.paint,
            present: times.present,
            commit: times.commit,
            prev_present: prev.present + prev.commit,
            still_looks: 0,
            since_still: None,
        }
    }
}

/// What [`DragFrames`] saw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DragSummary {
    pub pacing: PacingSummary,
    pub paint_ms_p50: f64,
    pub paint_ms_p95: f64,
    pub dirty_px_p95: u64,
    /// The longest gap between two frames recorded with their times.
    pub worst_gap: Option<GapBreakdown>,
    /// The refreshes the frames showed on, over every window ([`RefreshCount::and`]).
    pub refreshes: RefreshCount,
    /// How the frames reached the screen.
    pub modes: PresentModes,
    /// The frames that waited until just past a refresh ([`crate::vblank_guard`]).
    pub vblank_waits: u32,
    /// The frames a move presented without waiting for the frame signal, on a display in
    /// variable refresh ([`crate::vblank_guard::VblankClock::input_frame_due`]).
    pub vrr_frames: u32,
}

impl DragFrames {
    /// A drag starting now: with the compositor's counts, for its log
    /// ([`crate::compositor_stats`]).
    pub(crate) fn starting() -> DragFrames {
        DragFrames {
            compositor_start: Some(CompositorSample::now()),
            ..DragFrames::default()
        }
    }

    /// Counts a frame presented at `at`, which took `paint` to paint and present and
    /// changed `dirty_px` pixels.
    pub(crate) fn record(&mut self, at: Instant, paint: Duration, dirty_px: u64) {
        self.still_looks = 0;
        self.last_still = None;
        self.pacing.record(at);
        self.paint_ms.push(paint.as_secs_f64() * 1000.0);
        self.dirty_px.push(dirty_px);
    }

    /// As [`DragFrames::record`], with how the frame came (`times`): the longest gap
    /// between two frames recorded so is kept with its breakdown ([`GapBreakdown`]).
    pub(crate) fn record_timed(
        &mut self,
        at: Instant,
        paint: Duration,
        dirty_px: u64,
        times: FrameTimes,
    ) {
        let (still_looks, last_still) = (self.still_looks, self.last_still);
        self.record(at, paint, dirty_px);
        if let Some((prev_at, prev)) = &self.last_times {
            let gap = GapBreakdown {
                still_looks,
                since_still: last_still.map(|s| at.saturating_duration_since(s)),
                ..GapBreakdown::between(*prev_at, prev, at, &times)
            };
            if self.worst_gap.is_none_or(|w| gap.gap > w.gap) {
                self.worst_gap = Some(gap);
            }
        }
        self.last_times = Some((at, times));
    }

    /// The loop looked at the pointer at `at`, during the drag, and found it where the
    /// selection already was: counted for the gap the next frame closes, to tell a pointer
    /// held still from a stall ([`GapBreakdown::still_looks`]).
    pub(crate) fn pointer_still(&mut self, at: Instant) {
        self.still_looks = self.still_looks.saturating_add(1);
        self.last_still = Some(at);
    }

    /// Counts how a present of the drag reached the screen ([`PresentModes::record`]).
    pub(crate) fn record_mode(&mut self, mode: Option<&'static str>) {
        self.modes.record(mode);
    }

    /// Whether this drag frame should query `IDXGISwapChainMedia::GetFrameStatisticsMedia`:
    /// frame 0 and every 64th frame thereafter, avoiding 240 DWM kernel queries per second
    /// while still capturing composition-mode diagnostics for every drag.
    pub(crate) fn should_sample_mode(&self) -> bool {
        let n = self.paint_ms.len();
        n == 1 || (n & 63) == 0
    }

    /// Counts the frame statistics of window `window`'s swap chain, taken after one of its
    /// frames of the drag was presented ([`RefreshTally::push`], whose answer it returns).
    pub(crate) fn record_swap(
        &mut self,
        window: usize,
        sample: Option<SwapSample>,
    ) -> Option<Stretch> {
        if self.refreshes.len() <= window {
            self.refreshes
                .resize_with(window + 1, RefreshTally::default);
        }
        self.refreshes.get_mut(window)?.push(sample)
    }

    /// The frames so far; `None` before the first.
    pub(crate) fn summary(&self) -> Option<DragSummary> {
        let pacing = self.pacing.summary()?;
        let mut paint = self.paint_ms.clone();
        paint.sort_by(f64::total_cmp);
        let mut dirty = self.dirty_px.clone();
        dirty.sort_unstable();
        Some(DragSummary {
            pacing,
            paint_ms_p50: nearest_rank(&paint, 50)?,
            paint_ms_p95: nearest_rank(&paint, 95)?,
            dirty_px_p95: nearest_rank(&dirty, 95)?,
            worst_gap: self.worst_gap,
            refreshes: self
                .refreshes
                .iter()
                .fold(RefreshCount::default(), |a, t| a.and(t.count())),
            modes: self.modes,
            vblank_waits: self.vblank_waits,
            vrr_frames: self.vrr_frames,
        })
    }

    /// Counts a frame that waited until just past a refresh ([`crate::vblank_guard`]).
    pub(crate) fn waited_for_vblank(&mut self) {
        self.vblank_waits = self.vblank_waits.saturating_add(1);
    }

    /// Counts a frame a move presented without waiting for the frame signal, on a display
    /// in variable refresh ([`crate::vblank_guard::VblankClock::input_frame_due`]).
    pub(crate) fn paced_by_input(&mut self) {
        self.vrr_frames = self.vrr_frames.saturating_add(1);
    }
}

/// What [`RefreshTally`] counted on one display, or on several added up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RefreshCount {
    /// The refreshes counted: those between the first sample and the last, less pauses.
    pub refreshes: u32,
    /// How many of them showed a new frame.
    pub new_frames: u32,
    /// How many showed none: the frame before stayed on screen.
    pub missed: u32,
    /// The most refreshes one frame stayed on screen (1 when every refresh had a new frame;
    /// 0 when nothing was counted). Where samples are further apart than a frame, the
    /// missed refreshes between them count as one run, so it is at most this.
    pub worst_gap: u32,
    /// Stretches left out as pauses: more than [`RefreshTally::PAUSE`] refreshes in a row
    /// without a new frame, where nothing was presented (the pointer held still).
    pub pauses: u32,
    /// Samples without statistics (Windows could not say).
    pub unavailable: u32,
    /// Samples whose counts went back (statistics disjoint, or a counter restarted): the
    /// count goes on from them.
    pub resets: u32,
    /// The display's refresh period as the samples measure it (`SyncQPCTime` over
    /// `SyncRefreshCount`), pauses included: the QPC ticks and refreshes between the first
    /// two samples that counted any, and over every stretch ([`RefreshCount::refresh_ms`]).
    pub first_period: Option<(i64, u32)>,
    pub period_ticks: i64,
    pub period_refreshes: u32,
    /// The display's refresh period over active (non-pause) stretches only, excluding
    /// pre-drag or mid-drag idle pauses (`missed > RefreshTally::PAUSE`).
    pub active_period_ticks: i64,
    pub active_period_refreshes: u32,
}

impl RefreshCount {
    /// Both counts together, as of two displays: the sums, and the worse worst gap.
    pub(crate) fn and(self, o: RefreshCount) -> RefreshCount {
        RefreshCount {
            refreshes: self.refreshes.saturating_add(o.refreshes),
            new_frames: self.new_frames.saturating_add(o.new_frames),
            missed: self.missed.saturating_add(o.missed),
            worst_gap: self.worst_gap.max(o.worst_gap),
            pauses: self.pauses.saturating_add(o.pauses),
            unavailable: self.unavailable.saturating_add(o.unavailable),
            resets: self.resets.saturating_add(o.resets),
            first_period: self.first_period.or(o.first_period),
            period_ticks: self.period_ticks.saturating_add(o.period_ticks),
            period_refreshes: self.period_refreshes.saturating_add(o.period_refreshes),
            active_period_ticks: self
                .active_period_ticks
                .saturating_add(o.active_period_ticks),
            active_period_refreshes: self
                .active_period_refreshes
                .saturating_add(o.active_period_refreshes),
        }
    }

    /// The refresh period in milliseconds, given the QPC ticks per second `freq`: of the
    /// first stretch measured and the mean over all; `None` where nothing was measured. A
    /// fixed 240 Hz shows 4.17 for both; a display whose refresh follows the frames
    /// (variable refresh) shows longer periods, up to its lowest rate's.
    pub(crate) fn refresh_ms(&self, freq: i64) -> (Option<f64>, Option<f64>) {
        let ms = |ticks: i64, refreshes: u32| {
            (refreshes > 0 && freq > 0)
                .then(|| ticks as f64 * 1000.0 / freq as f64 / f64::from(refreshes))
        };
        (
            self.first_period.and_then(|(t, r)| ms(t, r)),
            ms(self.period_ticks, self.period_refreshes),
        )
    }

    /// Mean refresh period in milliseconds across active (non-pause) stretches only,
    /// excluding idle stretches before or between drag segments.
    pub(crate) fn active_refresh_ms(&self, freq: i64) -> Option<f64> {
        (self.active_period_refreshes > 0 && freq > 0).then(|| {
            self.active_period_ticks as f64 * 1000.0
                / freq as f64
                / f64::from(self.active_period_refreshes)
        })
    }
}

/// The refreshes between two samples of a [`RefreshTally`]: how many passed, and how many of
/// them showed no new frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stretch {
    pub refreshes: u32,
    pub missed: u32,
}

/// Counts, from a swap chain's frame statistics taken after each frame presented
/// ([`snip_render::Target::swap_sample`]), which of the display's refreshes showed a new
/// frame: between two samples `SyncRefreshCount` tells the refreshes that passed and
/// `PresentCount` the new frames shown in them; a refresh that passed without one is
/// missed (the frame before stayed on screen). Plain arithmetic on the samples given, so
/// the overlay can ask it after each frame whether that one came late.
#[derive(Debug, Clone, Default)]
pub(crate) struct RefreshTally {
    last: Option<SwapSample>,
    /// Refreshes without a new frame since the last one, in counted stretches.
    run: u32,
    count: RefreshCount,
}

impl RefreshTally {
    /// More refreshes in a row than this without a new frame are a pause (the pointer held
    /// still, nothing presented), not misses: 33 ms at 240 Hz. A late frame misses one or
    /// two.
    pub(crate) const PAUSE: u32 = 8;

    /// Counts `sample` (`None`: Windows could not say) and returns the refreshes since the
    /// sample before, with those missed; `None` when nothing was counted (the first sample,
    /// one without statistics, after a reset, or a pause).
    pub(crate) fn push(&mut self, sample: Option<SwapSample>) -> Option<Stretch> {
        let c = &mut self.count;
        let Some(now) = sample else {
            c.unavailable = c.unavailable.saturating_add(1);
            return None;
        };
        let before = self.last.replace(now)?;
        let (Some(frames), Some(passed), true) = (
            now.present_count.checked_sub(before.present_count),
            now.sync_refresh_count
                .checked_sub(before.sync_refresh_count),
            now.sync_qpc >= before.sync_qpc,
        ) else {
            c.resets = c.resets.saturating_add(1);
            self.run = 0;
            return None;
        };
        let ticks = now.sync_qpc - before.sync_qpc;
        if passed > 0 {
            c.first_period.get_or_insert((ticks, passed));
            c.period_ticks = c.period_ticks.saturating_add(ticks);
            c.period_refreshes = c.period_refreshes.saturating_add(passed);
        }
        let missed = passed.saturating_sub(frames);
        if missed > Self::PAUSE {
            c.pauses = c.pauses.saturating_add(1);
            self.run = 0;
            return None;
        }
        if passed > 0 {
            c.active_period_ticks = c.active_period_ticks.saturating_add(ticks);
            c.active_period_refreshes = c.active_period_refreshes.saturating_add(passed);
        }
        c.refreshes = c.refreshes.saturating_add(passed);
        c.new_frames = c.new_frames.saturating_add(frames.min(passed));
        c.missed = c.missed.saturating_add(missed);
        self.run = self.run.saturating_add(missed);
        if frames > 0 && passed > 0 {
            c.worst_gap = c.worst_gap.max(self.run.saturating_add(1));
            self.run = 0;
        }
        Some(Stretch {
            refreshes: passed,
            missed,
        })
    }

    /// What it counted so far.
    pub(crate) fn count(&self) -> RefreshCount {
        self.count
    }
}

/// How the frames that changed Window mode's highlight came: whether each presented while
/// the move that changed it was handled, why, and how long after the move.
#[derive(Debug, Clone, Default)]
pub(crate) struct HighlightTiming {
    at_once: u32,
    deferred: u32,
    /// How many changes were caught by reading the pointer on the compositor's clock, and
    /// how many by a move message.
    by_clock: u32,
    by_message: u32,
    /// How many came each way, in the order first seen.
    how: Vec<(&'static str, u32)>,
    /// From the move message to the present call, in microseconds.
    delay_us: Vec<u64>,
}

/// What [`HighlightTiming`] saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HighlightSummary {
    pub at_once: u32,
    pub deferred: u32,
    pub by_clock: u32,
    pub by_message: u32,
    /// `name=count` for each way, space separated.
    pub how: String,
    /// `None` before the first frame.
    pub delay_us_p50: Option<u64>,
    pub delay_us_p95: Option<u64>,
    pub delay_us_max: Option<u64>,
}

impl HighlightTiming {
    /// Counts a frame that came `how`, presented at once (`at_once`) or after waiting for
    /// its frame signal, `delay` after its move, which the compositor's clock caught
    /// (`by_clock`) or a move message did.
    pub(crate) fn record(
        &mut self,
        how: &'static str,
        at_once: bool,
        by_clock: bool,
        delay: Duration,
    ) {
        if by_clock {
            self.by_clock = self.by_clock.saturating_add(1);
        } else {
            self.by_message = self.by_message.saturating_add(1);
        }
        if at_once {
            self.at_once = self.at_once.saturating_add(1);
        } else {
            self.deferred = self.deferred.saturating_add(1);
        }
        match self.how.iter_mut().find(|(name, _)| *name == how) {
            Some((_, n)) => *n = n.saturating_add(1),
            None => self.how.push((how, 1)),
        }
        self.delay_us
            .push(u64::try_from(delay.as_micros()).unwrap_or(u64::MAX));
    }

    pub(crate) fn summary(&self) -> HighlightSummary {
        let mut delay = self.delay_us.clone();
        delay.sort_unstable();
        HighlightSummary {
            at_once: self.at_once,
            deferred: self.deferred,
            by_clock: self.by_clock,
            by_message: self.by_message,
            how: self
                .how
                .iter()
                .map(|(name, n)| format!("{name}={n}"))
                .collect::<Vec<_>>()
                .join(" "),
            delay_us_p50: nearest_rank(&delay, 50),
            delay_us_p95: nearest_rank(&delay, 95),
            delay_us_max: delay.last().copied(),
        }
    }
}

/// The `percent` percentile of `sorted` by nearest rank: the smallest value at least
/// `percent` of them do not exceed. `None` when empty.
fn nearest_rank<T: Copy>(sorted: &[T], percent: usize) -> Option<T> {
    let rank = (sorted.len() * percent).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drag_summary_has_the_paint_and_dirty_percentiles() {
        assert_eq!(DragFrames::default().summary(), None);
        let t0 = Instant::now();
        let mut d = DragFrames::default();
        for i in 1..=20u64 {
            d.record(t0 + ms(i * 4), Duration::from_micros(i * 100), i * 1000);
        }
        let s = d.summary().unwrap_or_else(|| unreachable!());
        assert_eq!(s.pacing.frames, 20);
        assert_eq!(s.pacing.longest_gap, ms(4));
        assert!((s.paint_ms_p50 - 1.0).abs() < 1e-9, "{s:?}");
        assert!((s.paint_ms_p95 - 1.9).abs() < 1e-9, "{s:?}");
        assert_eq!(s.dirty_px_p95, 19_000);
        assert_eq!(s.vblank_waits, 0);
        d.waited_for_vblank();
        d.waited_for_vblank();
        assert_eq!(d.summary().map(|s| s.vblank_waits), Some(2));
    }

    fn times(signal: Option<Instant>, messages: u32, handling_us: u64) -> FrameTimes {
        FrameTimes {
            signal,
            messages,
            handling: Duration::from_micros(handling_us),
            paint: Duration::from_micros(300),
            present: Duration::from_micros(100),
            commit: Duration::from_micros(50),
        }
    }

    #[test]
    fn the_longest_gap_keeps_what_made_it_up() {
        let t0 = Instant::now();
        let us = |n: u64| t0 + Duration::from_micros(n);
        let mut d = DragFrames::default();
        // Signals every 4.2 ms, each frame painted 0.1 ms after its signal, but the third
        // 2.4 ms after it: 9 messages handled first, for 2.2 ms.
        d.record_timed(us(100), ms(0), 1, times(Some(us(0)), 0, 0));
        d.record_timed(us(4300), ms(0), 1, times(Some(us(4200)), 1, 20));
        d.record_timed(us(10_800), ms(0), 1, times(Some(us(8400)), 9, 2200));
        d.record_timed(us(12_700), ms(0), 1, times(Some(us(12_600)), 0, 0));
        let w = d
            .summary()
            .and_then(|s| s.worst_gap)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(w.gap, Duration::from_micros(6500));
        assert_eq!(w.signal_gap, Some(Duration::from_micros(4200)));
        assert_eq!(w.wait, Some(Duration::from_micros(2400)));
        assert_eq!(w.prev_wait, Some(Duration::from_micros(100)));
        assert_eq!((w.messages, w.handling), (9, Duration::from_micros(2200)));
        assert_eq!(w.prev_present, Duration::from_micros(150));
        // The gap is the signals' gap plus this frame's wait less the previous one's.
        assert_eq!(
            w.gap,
            w.signal_gap.unwrap_or_default() + w.wait.unwrap_or_default()
                - w.prev_wait.unwrap_or_default()
        );
    }

    #[test]
    fn the_longest_gap_tells_a_still_pointer_from_a_stall() {
        let t0 = Instant::now();
        let at = |n: u64| t0 + ms(n);
        let mut d = DragFrames::default();
        d.record_timed(at(0), ms(0), 1, times(Some(at(0)), 0, 0));
        // A look before the next frame belongs to the 8 ms gap it closes.
        d.pointer_still(at(4));
        d.record_timed(at(8), ms(0), 1, times(Some(at(8)), 0, 0));
        // Held still for 300 ms: the loop looked every 4 ms and found it unmoved.
        for k in 1..75 {
            d.pointer_still(at(8 + 4 * k));
        }
        d.record_timed(at(308), ms(0), 1, times(Some(at(304)), 0, 0));
        let w = d
            .summary()
            .and_then(|s| s.worst_gap)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(w.gap, ms(300));
        assert_eq!((w.still_looks, w.since_still), (74, Some(ms(4))));
        // A stall: a longer gap in which nothing looked.
        d.record_timed(at(708), ms(0), 1, times(Some(at(707)), 0, 0));
        let w = d
            .summary()
            .and_then(|s| s.worst_gap)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(w.gap, ms(400));
        assert_eq!((w.still_looks, w.since_still), (0, None));
    }

    #[test]
    fn frames_without_times_have_no_gap_breakdown() {
        let t0 = Instant::now();
        let mut d = DragFrames::default();
        d.record(t0, ms(0), 1);
        d.record(t0 + ms(9), ms(0), 1);
        assert_eq!(d.summary().and_then(|s| s.worst_gap), None);
        // An unknown signal leaves the parts that need it unknown.
        d.record_timed(t0 + ms(10), ms(0), 1, times(None, 0, 0));
        d.record_timed(t0 + ms(14), ms(0), 1, times(Some(t0 + ms(13)), 0, 0));
        let w = d
            .summary()
            .and_then(|s| s.worst_gap)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(w.gap, ms(4));
        assert_eq!((w.signal_gap, w.prev_wait), (None, None));
        assert_eq!(w.wait, Some(ms(1)));
    }

    /// A sample: present `present` shown by refresh `refresh`, 4.2 ms of ticks each.
    fn at(present: u32, refresh: u32) -> Option<SwapSample> {
        Some(SwapSample {
            present_count: present,
            present_refresh_count: refresh,
            sync_refresh_count: refresh,
            sync_qpc: i64::from(refresh) * 42_000,
        })
    }

    fn count(samples: &[Option<SwapSample>]) -> RefreshCount {
        let mut t = RefreshTally::default();
        for s in samples {
            t.push(*s);
        }
        t.count()
    }

    #[test]
    fn a_new_frame_every_refresh_misses_none() {
        // Sampled every frame, and every other frame (the statistics a frame behind).
        let every: Vec<_> = (0..20).map(|k| at(100 + k, 5000 + k)).collect();
        let c = count(&every);
        assert_eq!((c.refreshes, c.new_frames, c.missed), (19, 19, 0));
        assert_eq!(c.worst_gap, 1);
        let every_other = [at(100, 5000), at(100, 5000), at(102, 5002), at(104, 5004)];
        let c = count(&every_other);
        assert_eq!(
            (c.refreshes, c.new_frames, c.missed, c.worst_gap),
            (4, 4, 0, 1)
        );
    }

    #[test]
    fn a_skipped_refresh_is_one_missed_and_a_gap_of_two() {
        let mut t = RefreshTally::default();
        assert_eq!(t.push(at(100, 5000)), None);
        let stretch = |refreshes, missed| Some(Stretch { refreshes, missed });
        assert_eq!(t.push(at(101, 5001)), stretch(1, 0));
        // Present 102 showed two refreshes after 101.
        assert_eq!(t.push(at(102, 5003)), stretch(2, 1));
        // A sample before the next frame showed: the refresh it passed counts once.
        assert_eq!(t.push(at(102, 5004)), stretch(1, 1));
        assert_eq!(t.push(at(103, 5005)), stretch(1, 0));
        let c = t.count();
        assert_eq!((c.refreshes, c.new_frames, c.missed), (5, 3, 2));
        assert_eq!(c.worst_gap, 2);
        // Stretches further apart: the misses between count as one run, at most.
        let c = count(&[at(100, 5000), at(103, 5005)]);
        assert_eq!(
            (c.refreshes, c.new_frames, c.missed, c.worst_gap),
            (5, 3, 2, 3)
        );
    }

    #[test]
    fn resets_missing_statistics_and_pauses_are_not_counted() {
        let c = count(&[
            at(100, 5000),
            None,
            at(101, 5001),
            // The counters restart (statistics disjoint): no gap across.
            at(3, 40),
            at(4, 41),
            // The pointer held still for 36 refreshes: a pause.
            at(5, 78),
            at(6, 79),
        ]);
        assert_eq!((c.refreshes, c.new_frames, c.missed), (3, 3, 0));
        assert_eq!((c.unavailable, c.resets, c.pauses), (1, 1, 1));
        assert_eq!(c.worst_gap, 1);
        // Time going back is a reset too.
        let back = SwapSample {
            sync_qpc: 0,
            ..at(101, 5001).unwrap_or_else(|| unreachable!())
        };
        let c = count(&[at(100, 5000), Some(back)]);
        assert_eq!((c.refreshes, c.resets), (0, 1));
        assert_eq!(count(&[]), RefreshCount::default());
    }

    #[test]
    fn the_refresh_period_is_measured_from_the_samples() {
        let tick = |present, refresh, qpc| {
            Some(SwapSample {
                present_count: present,
                present_refresh_count: refresh,
                sync_refresh_count: refresh,
                sync_qpc: qpc,
            })
        };
        let c = count(&[
            // 4.2 ms, at 10 MHz ticks.
            tick(100, 5000, 0),
            tick(101, 5001, 42_000),
            // One refresh of 34 ms: the display waited for the frame (variable refresh).
            tick(102, 5002, 382_000),
            // A pause counts too: 10 refreshes of 4.2 ms.
            tick(103, 5012, 802_000),
            // A reset does not.
            tick(3, 40, 900_000),
        ]);
        assert_eq!(c.first_period, Some((42_000, 1)));
        assert_eq!((c.period_ticks, c.period_refreshes), (802_000, 12));
        let (first, mean) = c.refresh_ms(10_000_000);
        let near = |v: Option<f64>, want: f64| v.is_some_and(|v| (v - want).abs() < 1e-9);
        assert!(near(first, 4.2), "{first:?}");
        assert!(near(mean, 802.0 / 12.0 / 10.0), "{mean:?}");
        assert_eq!(
            count(&[tick(1, 10, 0)]).refresh_ms(10_000_000),
            (None, None)
        );
        // Over two windows: the first window's first stretch, the sums of both.
        let both = c.and(count(&[tick(1, 10, 0), tick(2, 11, 50_000)]));
        assert_eq!(both.first_period, Some((42_000, 1)));
        assert_eq!((both.period_ticks, both.period_refreshes), (852_000, 13));
    }

    #[test]
    fn a_drag_adds_up_its_windows_refreshes() {
        let mut d = DragFrames::default();
        let t0 = Instant::now();
        d.record(t0, ms(0), 1);
        for k in 0..4 {
            d.record_swap(1, at(10 + k, 900 + k));
        }
        d.record_swap(0, at(50, 300));
        d.record_swap(0, at(51, 303));
        let r = d.summary().map(|s| s.refreshes).unwrap_or_default();
        assert_eq!(
            (r.refreshes, r.new_frames, r.missed, r.worst_gap),
            (6, 4, 2, 3)
        );
    }

    #[test]
    fn a_drag_tallies_presentation_modes() {
        let t0 = Instant::now();
        let mut d = DragFrames::default();
        d.record(t0, ms(1), 100);
        d.record(t0 + ms(4), ms(1), 100);
        for mode in [
            Some("composed"),
            Some("overlay"),
            Some("overlay"),
            None,
            Some("none"),
            Some("failure"),
            Some("overlay"),
        ] {
            d.record_mode(mode);
        }
        let s = d.summary().unwrap_or_else(|| unreachable!());
        let m = s.modes;
        assert_eq!(
            (m.composed, m.overlay, m.none, m.failed, m.unknown),
            (1, 3, 1, 1, 1)
        );
        assert_eq!(m.last, Some("overlay"));
        // Unknown before the first sample.
        let mut d = DragFrames::default();
        d.record(t0, ms(1), 1);
        let s = d.summary().unwrap_or_else(|| unreachable!());
        assert_eq!(s.modes.last, None);
    }

    #[test]
    fn highlight_timing_counts_each_way_and_the_delays() {
        let empty = HighlightTiming::default().summary();
        assert_eq!((empty.at_once, empty.deferred), (0, 0));
        assert_eq!(empty.how, "");
        assert_eq!(empty.delay_us_p50, None);
        let mut t = HighlightTiming::default();
        for us in 1..=18u64 {
            t.record("ready", true, us % 3 == 0, Duration::from_micros(us * 10));
        }
        t.record(
            "deferred_signal_never_came",
            false,
            false,
            Duration::from_micros(4000),
        );
        t.record("ready", true, true, Duration::from_micros(5));
        let s = t.summary();
        assert_eq!((s.at_once, s.deferred), (19, 1));
        assert_eq!((s.by_clock, s.by_message), (7, 13));
        assert_eq!(s.how, "ready=19 deferred_signal_never_came=1");
        assert_eq!(s.delay_us_p50, Some(90));
        assert_eq!(s.delay_us_p95, Some(180));
        assert_eq!(s.delay_us_max, Some(4000));
    }

    #[test]
    fn one_frame_is_every_percentile() {
        assert_eq!(nearest_rank(&[7], 50), Some(7));
        assert_eq!(nearest_rank(&[7], 95), Some(7));
        assert_eq!(nearest_rank::<u8>(&[], 95), None);
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn nothing_recorded_has_no_summary_and_one_frame_has_no_gap() {
        assert_eq!(FramePacing::default().summary(), None);
        let mut p = FramePacing::default();
        p.record(Instant::now());
        assert_eq!(
            p.summary(),
            Some(PacingSummary {
                frames: 1,
                span: Duration::ZERO,
                longest_gap: Duration::ZERO,
            })
        );
    }

    #[test]
    fn longest_gap_and_span() {
        let t0 = Instant::now();
        let mut p = FramePacing::default();
        for offset in [0, 4, 8, 21, 25] {
            p.record(t0 + ms(offset));
        }
        assert_eq!(
            p.summary(),
            Some(PacingSummary {
                frames: 5,
                span: ms(25),
                longest_gap: ms(13),
            })
        );
    }

    #[test]
    fn a_time_going_back_counts_as_no_gap() {
        let t0 = Instant::now();
        let mut p = FramePacing::default();
        p.record(t0 + ms(10));
        p.record(t0 + ms(5));
        let s = p.summary();
        assert_eq!(s.map(|s| s.longest_gap), Some(Duration::ZERO));
        assert_eq!(s.map(|s| s.span), Some(Duration::ZERO));
    }

    #[test]
    fn a_fade_keeps_its_first_gap_apart_and_breaks_down_the_longest() {
        let t0 = Instant::now();
        let us = |n: u64| t0 + Duration::from_micros(n);
        let busy = Duration::from_micros(500);
        let idle = |waited_us: u64, procs_us: u64| {
            let mut a = Activity::ZERO;
            a.waited = Duration::from_micros(waited_us);
            if procs_us > 0 {
                a.message(0x8046, Duration::from_micros(procs_us));
            }
            a
        };
        let mut f = FadeFrames::shown_at(t0);
        // The frame that starts the fade at 1 ms, then a 9 ms first gap (the bars' warm-up),
        // then frames every 4.2 ms but one painted 2.5 ms after its signal (a message first).
        f.started(
            us(1_000),
            times(Some(us(900)), 0, 0),
            busy,
            None,
            10_000,
            15_000,
            Some(1),
        );
        f.observe_first_sync(Some(SwapSample {
            present_count: 1,
            present_refresh_count: 100,
            sync_refresh_count: 100,
            sync_qpc: 55_000,
        }));
        f.record(
            us(10_000),
            times(Some(us(9_900)), 0, 0),
            busy,
            idle(1_000, 7_400),
            None,
            true,
        );
        f.record(
            us(14_200),
            times(Some(us(14_100)), 0, 0),
            busy,
            idle(3_600, 0),
            None,
            false,
        );
        f.record(
            us(20_900),
            times(Some(us(18_300)), 1, 2_500),
            busy,
            idle(3_600, 2_500),
            None,
            false,
        );
        f.record(
            us(22_500),
            times(Some(us(22_400)), 0, 0),
            busy,
            idle(1_000, 0),
            None,
            false,
        );
        let fp = f.first_present().unwrap();
        assert_eq!(fp.since_show, Some(Duration::from_micros(1_000)));
        assert_eq!(fp.busy, busy);
        assert_eq!(fp.paint_to_sync_ms(10_000_000), Some(4.5));
        assert_eq!(fp.commit_to_sync_ms(10_000_000), Some(4.0));
        let s = f.summary().unwrap();
        // The first gap is not the fade's longest, as before it was counted.
        assert_eq!(s.frames, 4);
        assert_eq!(s.longest_gap, Duration::from_micros(6_700));
        let first = f.first_gap().unwrap();
        assert_eq!(
            (first.index, first.gap.gap, first.highlight),
            (1, Duration::from_micros(9_000), true)
        );
        assert_eq!(first.activity.procs, Duration::from_micros(7_400));
        let g = f.worst_gap().unwrap();
        assert_eq!(g.index, 3);
        assert_eq!(g.since_show, Some(Duration::from_micros(20_900)));
        assert_eq!(g.gap.gap, Duration::from_micros(6_700));
        assert_eq!(g.gap.wait, Some(Duration::from_micros(2_600)));
        assert_eq!(g.prev_busy, busy);
        assert_eq!(g.activity.messages, 1);
        // 6.7 ms = 0.5 the frame before + 3.6 waiting + 2.5 the message + 0.1 the rest.
        assert_eq!(g.other(), Duration::from_micros(100));
        assert_eq!(f.refreshes().refreshes, 0);
    }

    #[test]
    fn active_refresh_period_excludes_pre_drag_idle_pauses() {
        let tick = |present, refresh, qpc| {
            Some(SwapSample {
                present_count: present,
                present_refresh_count: refresh,
                sync_refresh_count: refresh,
                sync_qpc: qpc,
            })
        };
        // Pre-drag idle stretch: 50 refreshes at 16.0 ms (800 ms), then 10 active refreshes
        // at 6.0 ms (60 ms).
        let c = count(&[
            tick(1, 100, 0),
            tick(2, 150, 8_000_000),
            tick(7, 155, 8_300_000),
            tick(12, 160, 8_600_000),
        ]);
        let (_, all_mean) = c.refresh_ms(10_000_000);
        let active_mean = c.active_refresh_ms(10_000_000);
        assert!(
            all_mean.is_some_and(|v| (v - 860.0 / 60.0).abs() < 1e-6),
            "all mean includes pre-drag pause: {all_mean:?}"
        );
        assert!(
            active_mean.is_some_and(|v| (v - 6.0).abs() < 1e-6),
            "active mean excludes pre-drag pause: {active_mean:?}"
        );
    }

    #[test]
    fn observe_first_sync_retries_after_initial_disjoint_none() {
        let base = Instant::now();
        let us = |n| base + Duration::from_micros(n);
        let mut f = FadeFrames::shown_at(us(0));
        let busy = Duration::from_micros(500);
        f.started(
            us(1_000),
            times(None, 0, 0),
            busy,
            None,
            10_000,
            15_000,
            Some(1),
        );
        let mut calls = 0u32;
        f.sample_first_sync(|| {
            calls += 1;
            if calls == 1 {
                None
            } else {
                Some(SwapSample {
                    present_count: 1,
                    present_refresh_count: 10,
                    sync_refresh_count: 10,
                    sync_qpc: 55_000,
                })
            }
        });
        assert_eq!(calls, 2);
        assert_eq!(
            f.first_present().unwrap().paint_to_sync_ms(10_000_000),
            Some(4.5)
        );
    }
}
