//! What the overlay writes to the log.

use std::time::Duration;

use tracing::info;
use windows::Win32::System::Performance::QueryPerformanceFrequency;

use super::{Shape, State, cursor_pos, system_cursor};
use crate::compositor_stats::CompositorSample;
use crate::frame_pacing::{DragFrames, FadeFrames, FadeGap};

impl State {
    /// Logs whether the pointer can be seen: Windows' cursor flags (0 hidden, 1 showing,
    /// 2 suppressed), whether the shape shown is the one the overlay chose (`shape`, `None`
    /// when it set none), whether no shape is shown at all, and the monitor (layout index)
    /// the pointer is on, and at "settled" how the bar's window reaches the screen (`present`).
    /// `when` tells the moment: "shown" or "settled" (the entrance animation over).
    /// `read_ms` is how long the pointer reads took.
    pub(super) fn log_pointer(&self, shape: Option<Shape>, when: &'static str) {
        let reading = std::time::Instant::now();
        let pos = cursor_pos();
        let cursor = snip_win::cursor_state();
        let read_ms = snip_capture::ms(reading.elapsed());
        let monitor = pos.and_then(|p| {
            self.layout
                .monitors()
                .iter()
                .position(|m| m.bounds.contains(p))
        });
        let shape_name = shape.map(Shape::name);
        // How the bar's window reaches the screen, once the entrance is over only: right after
        // the first present Windows cannot tell yet, and the statistics call would sit between
        // the first frame and the second.
        let present = if when == "settled" {
            self.presentation_mode()
        } else {
            None
        };
        match cursor {
            Some(state) => {
                let ours =
                    shape.and_then(system_cursor).map(|c| c.0 as isize) == Some(state.handle);
                info!(
                    when,
                    flags = state.flags,
                    ours,
                    shape = ?shape_name,
                    blank = state.handle == 0,
                    present = ?present,
                    monitor = ?monitor,
                    read_ms,
                    "overlay pointer"
                );
            }
            None => info!(
                when,
                shape = ?shape_name,
                monitor = ?monitor,
                read_ms,
                "overlay pointer: GetCursorInfo failed"
            ),
        }
    }

    /// Writes the "shown" pointer log the show left pending ([`State::shown_pointer`]), once.
    pub(super) fn log_shown_pointer(&mut self) {
        if let Some(shape) = self.shown_pointer.take() {
            let start = std::time::Instant::now();
            self.log_pointer(shape, "shown");
            self.shown_pointer_ms = Some(snip_capture::ms(start.elapsed()));
        }
    }

    /// How the bar's window reaches the screen ("composed" or "overlay"), for the log.
    fn presentation_mode(&self) -> Option<&'static str> {
        let s = self.session.as_ref()?;
        self.windows.get(s.bar_window)?.pacer().presentation_mode()
    }
}

/// Logs a fade of the dim the compositor ran on the bar's monitor: `phase` is "entrance"
/// (the dim rising) or "exit" (the dim fading out after closing), `compositor_ms` its
/// length, and `frames` (over `ms`, with `longest_gap_ms` between two) the frames painted
/// meanwhile, for input or the bars' own animations: none when the user did nothing.
/// `complete` is false when it was cut short (the overlay closed, or a new capture started).
///
/// Those frames' refreshes, from the swap chain's statistics after each (the frame that
/// started the fade included): `dxgi_refreshes` counted, `dxgi_missed` that showed no new
/// frame, `dxgi_worst_gap` the most refreshes one frame stayed (1: none missed).
///
/// `first_gap_*`: from the frame that started the fade (not counted in `frames`) to the
/// first counted. `gap_*`: the longest gap (`longest_gap_ms`), closed by counted frame
/// `gap_frame` (1 the first), `gap_at_ms` after the show began. Each breaks down as
/// [`FadeGap`]: `*_signal_ms` from the previous frame's signal to this one's, `*_wait_ms`
/// from this frame's signal to its painting (`*_prev_wait_ms` the previous frame's);
/// `*_prev_busy_ms` the previous frame from its painting to the end of its commit; then
/// after it, what the UI thread did ([`crate::turn_watch`]): `*_waited_ms` blocked in the
/// loop's wait, `*_procs_ms` in the overlay's window procedure for `*_messages` messages
/// (`*_msgs` the costliest kinds, with counts and time; sent messages included), `*_drain_ms`
/// in Core's drain of its events, `*_other_ms` the rest (other windows, the loop); last
/// this frame's `*_paint_ms`, `*_present_ms` and `*_commit_ms`.
pub(super) fn log_fade(phase: &'static str, length: Duration, own: &FadeFrames, complete: bool) {
    let s = own.summary();
    let r = own.refreshes();
    let to_ms = |d: Duration| (d.as_secs_f64() * 1_000_000.0).round() / 1000.0;
    let fp = own.first_present();
    let g = own.worst_gap();
    let f = own.first_gap();
    let msgs = |g: Option<FadeGap>| g.map(|g| tracing::field::display(g.activity.kinds_text()));
    let freq = crate::vblank_guard::qpc_freq();
    info!(
        phase,
        compositor_ms = to_ms(length),
        frames = s.map_or(0, |s| s.frames),
        ms = s.map_or(0.0, |s| to_ms(s.span)),
        longest_gap_ms = s.map_or(0.0, |s| to_ms(s.longest_gap)),
        complete,
        dxgi_refreshes = (s.is_some() || r.refreshes != 0).then_some(r.refreshes),
        dxgi_missed = (s.is_some() || r.missed != 0).then_some(r.missed),
        dxgi_worst_gap = (s.is_some() || r.worst_gap != 0).then_some(r.worst_gap),
        first_present_at_ms = fp.and_then(|p| p.since_show).map(to_ms),
        first_present_busy_ms = fp.map(|p| to_ms(p.busy)),
        first_present_paint_ms = fp.map(|p| to_ms(p.times.paint)),
        first_present_call_ms = fp.map(|p| to_ms(p.times.present)),
        first_present_commit_ms = fp.map(|p| to_ms(p.times.commit)),
        first_present_sync_ms = fp.and_then(|p| p.paint_to_sync_ms(freq)),
        first_present_commit_to_sync_ms = fp.and_then(|p| p.commit_to_sync_ms(freq)),
        first_repaint_highlight = f.map(|f| f.highlight),
        first_gap_ms = f.map(|f| to_ms(f.gap.gap)),
        first_gap_at_ms = f.and_then(|f| f.since_show).map(to_ms),
        first_gap_prev_busy_ms = f.map(|f| to_ms(f.prev_busy)),
        first_gap_waited_ms = f.map(|f| to_ms(f.activity.waited)),
        first_gap_procs_ms = f.map(|f| to_ms(f.activity.procs)),
        first_gap_drain_ms = f.map(|f| to_ms(f.activity.drain)),
        first_gap_other_ms = f.map(|f| to_ms(f.other())),
        first_gap_msgs = msgs(f),
        gap_frame = g.map(|g| g.index),
        gap_at_ms = g.and_then(|g| g.since_show).map(to_ms),
        gap_signal_ms = g.and_then(|g| g.gap.signal_gap).map(to_ms),
        gap_wait_ms = g.and_then(|g| g.gap.wait).map(to_ms),
        gap_prev_wait_ms = g.and_then(|g| g.gap.prev_wait).map(to_ms),
        gap_prev_busy_ms = g.map(|g| to_ms(g.prev_busy)),
        gap_waited_ms = g.map(|g| to_ms(g.activity.waited)),
        gap_procs_ms = g.map(|g| to_ms(g.activity.procs)),
        gap_messages = g.map(|g| g.activity.messages),
        gap_msgs = msgs(g),
        gap_drain_ms = g.map(|g| to_ms(g.activity.drain)),
        gap_other_ms = g.map(|g| to_ms(g.other())),
        gap_paint_ms = g.map(|g| to_ms(g.gap.paint)),
        gap_present_ms = g.map(|g| to_ms(g.gap.present)),
        gap_commit_ms = g.map(|g| to_ms(g.gap.commit)),
        "overlay animation"
    );
}

/// Logs how the frames of a drag of the selection came (button down to up, on every
/// monitor): how many, over how long, the longest time between two, and what painting and
/// presenting one took (`paint_ms`, on the UI thread) and how many pixels it changed.
///
/// Then which of the displays' refreshes showed a new frame, from the marks layers' frame
/// statistics after each frame ([`crate::frame_pacing::RefreshCount`], every monitor added
/// up): `dxgi_refreshes` counted, `dxgi_new_frames` of them with a new frame, `dxgi_missed`
/// without, `dxgi_worst_gap` the most refreshes one frame stayed (1: none missed);
/// `dxgi_pauses` stretches left out as the pointer held still, `dxgi_unavailable` samples
/// without statistics, `dxgi_resets` samples whose counts went back. `dxgi_refresh_ms_first`
/// and `dxgi_refresh_ms_mean` are the display's refresh period the samples measured, over
/// the drag's first stretch and on average, pauses included: 4.17 at a fixed 240 Hz, longer
/// where the refresh follows the frames (variable refresh).
///
/// Then what made up the longest gap (`worst_gap_*`, each frame timed from the start of its
/// painting; absent with fewer than two frames): `signal_ms` from the previous frame's
/// signal to this one's, as the loop's wait returned them; `wait_ms` from this frame's
/// signal to its painting (`prev_wait_ms` the previous frame's), of which `handling_ms` went
/// on `messages` messages handled first; this frame's `paint_ms` (to the present call),
/// `present_ms` (the call) and `commit_ms` (the dim's bands); `prev_present_ms` the previous
/// frame's present call and commit. The gap is `signal_ms + wait_ms - prev_wait_ms`.
/// `still_looks` counts the loop's reads of the pointer at frame signals inside the gap that
/// found it unmoved, and `since_still_ms` runs from the last of them to the frame: many,
/// up to just before the frame, mean the pointer was held still; none (and no
/// `since_still_ms`), that nothing looked: a stall.
///
/// Then how the presents reached the screen, sampled after each
/// ([`crate::frame_pacing::PresentModes`]): `present_composed` by the desktop compositor,
/// `present_overlay` on their own (independent flip or a hardware overlay plane), then
/// `present_none`, `present_failed`, `present_unknown` (Windows could not say), and
/// `present_last`, the last sample's.
///
/// `vblank_waits` counts the frames whose signal came just before a refresh and that
/// waited until just past it ([`crate::vblank_guard`]); `vrr_frames` those a move presented
/// at once, without waiting for the frame signal, as the display was in variable refresh
/// ([`crate::vblank_guard::VblankClock::input_frame_due`]).
///
/// Last, from the press to this line (`comp_ms`), the desktop compositor's frames
/// (`comp_frames`), the frames it presented to the first display (`display_presents`) and
/// that display's vblanks (`display_refreshes`), by DirectComposition's statistics
/// ([`crate::compositor_stats`]): at 240 Hz about 240 vblanks a second whatever the
/// presents; far fewer means the display ran at a variable rate.
pub(super) fn log_drag(drag: Option<DragFrames>) {
    if let Some(s) = drag.as_ref().and_then(DragFrames::summary) {
        let to_ms = |d: Duration| (d.as_secs_f64() * 1_000_000.0).round() / 1000.0;
        let w = s.worst_gap;
        let r = s.refreshes;
        let mut freq = 0i64;
        // SAFETY: `freq` is a live local. Once per drag, at its end.
        let _ = unsafe { QueryPerformanceFrequency(&mut freq) };
        let (refresh_first, refresh_mean) = r.refresh_ms(freq);
        let active_refresh_mean = r.active_refresh_ms(freq);
        let detailed = r.missed > 0 || s.pacing.longest_gap >= Duration::from_millis(12);
        let c = drag
            .as_ref()
            .filter(|_| detailed)
            .and_then(|d| d.compositor_start)
            .map(|start| CompositorSample::now().since(&start, freq));
        info!(
            frames = s.pacing.frames,
            ms = to_ms(s.pacing.span),
            longest_gap_ms = to_ms(s.pacing.longest_gap),
            paint_ms_p50 = s.paint_ms_p50,
            paint_ms_p95 = s.paint_ms_p95,
            dirty_px_p95 = s.dirty_px_p95,
            dxgi_refreshes = r.refreshes,
            dxgi_new_frames = r.new_frames,
            dxgi_missed = r.missed,
            dxgi_worst_gap = r.worst_gap,
            dxgi_pauses = r.pauses,
            dxgi_unavailable = r.unavailable,
            dxgi_resets = r.resets,
            dxgi_refresh_ms_first = refresh_first,
            dxgi_refresh_ms_mean = refresh_mean,
            dxgi_active_refresh_ms_mean = active_refresh_mean,
            worst_gap_signal_ms = w.and_then(|w| w.signal_gap).map(to_ms),
            worst_gap_wait_ms = w.and_then(|w| w.wait).map(to_ms),
            worst_gap_prev_wait_ms = w.and_then(|w| w.prev_wait).map(to_ms),
            worst_gap_handling_ms = w.map(|w| to_ms(w.handling)),
            worst_gap_messages = w.map(|w| w.messages),
            worst_gap_paint_ms = w.map(|w| to_ms(w.paint)),
            worst_gap_present_ms = w.map(|w| to_ms(w.present)),
            worst_gap_commit_ms = w.map(|w| to_ms(w.commit)),
            worst_gap_prev_present_ms = w.map(|w| to_ms(w.prev_present)),
            worst_gap_still_looks = w.map(|w| w.still_looks),
            worst_gap_since_still_ms = w.and_then(|w| w.since_still).map(to_ms),
            present_composed = (s.modes.composed != 0).then_some(s.modes.composed),
            present_overlay = (s.modes.overlay != 0).then_some(s.modes.overlay),
            present_none = (s.modes.none != 0).then_some(s.modes.none),
            present_failed = (s.modes.failed != 0).then_some(s.modes.failed),
            present_unknown = (s.modes.unknown != 0).then_some(s.modes.unknown),
            present_last = ?s.modes.last,
            vblank_waits = s.vblank_waits,
            vrr_frames = s.vrr_frames,
            comp_ms = c.map(|c| c.ms),
            comp_frames = c.and_then(|c| c.frames),
            display_presents = c.and_then(|c| c.presents),
            display_refreshes = c.and_then(|c| c.refreshes),
            "overlay drag"
        );
    }
}

/// Logs the frames that changed Window mode's highlight, if there were any: what each cost
/// to paint and present, how many pixels it changed, and how many were painted whole. Then
/// how they came (`timing`): `at_once` presented while their move was handled, `deferred`
/// waited for their window's frame signal; `how` counts them by reason ([`Go::name`] for
/// those at once: `ready` the signal was there, `taken` taken earlier with no frame since,
/// `shown` missing but the display had shown the last frame; [`deferred_name`] for the
/// others, by what had taken the signal); `by_clock` caught by reading the pointer at a
/// compositor frame while it moved ([`State::watch_pointer`]), `by_message` by a move
/// message; `delay_us_*` from the handling of the move (the message, or the clock's look)
/// to the present call. Last, how many frames of the flight between highlights were held
/// for the late latch (`hover_latched`).
pub(super) fn log_highlight(session: &super::Session, state: &State) {
    let log = &session.zone_log;
    if log.list.as_ref().is_some_and(|report| report.worker_lost) {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| tracing::warn!("zones: worker channel disconnected"));
    }
    let frames = session.highlight.summary();
    let t = session.highlight_timing.summary();
    let report = log
        .list
        .as_ref()
        .map(|r| r.to_string())
        .unwrap_or_else(|| "source=off list=off".into());
    info!(
        run=crate::app::run_token(),
        attempt=log.attempt,
        mode=?session.selection.mode(),
        zones=?state.rectangle_zones,
        light=?state.zones_light,
        progress=%report,
        wake_failed=log.wake_failed(),
        move_ms=log.offset(log.moved),
        eligible_ms=log.offset(log.eligible),
        hit_ms=log.offset(log.hit),
        light_ms=log.offset(log.lit),
        submitted_ms=log.offset(log.submitted),
        dark_ms=log.dark_ms(),
        dark_reason=log.dark_reason(),
        reason=log.reason(),
        outcome=log.outcome,
        frames=frames.as_ref().map_or(0,|s|s.pacing.frames),
        flight_steps=log.flight_steps,
        flight_worst_gap_ms=log.flight_gap.map(|d| d.as_secs_f64()*1000.),
        shown_pointer_ms=state.shown_pointer_ms,
        whole=session.highlight_whole,
        paint_ms_p50=frames.as_ref().map(|s|s.paint_ms_p50),
        paint_ms_p95=frames.as_ref().map(|s|s.paint_ms_p95),
        dirty_px_p95=frames.as_ref().map(|s|s.dirty_px_p95),
        at_once=t.at_once,
        deferred=t.deferred,
        by_clock=t.by_clock,
        by_message=t.by_message,
        how=%t.how,
        delay_us_p50=t.delay_us_p50,
        delay_us_p95=t.delay_us_p95,
        delay_us_max=t.delay_us_max,
        hover_latched=session.hover_latched,
        "overlay highlight"
    );
}
