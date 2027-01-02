//! Magnetic edges.

use super::*;

/// Session luma shared by magnetic edges and the zone panel worker.
#[derive(Default)]
pub(super) enum MagneticPixels {
    /// Neither a snap nor a window lacking native parts has needed the pixels.
    #[default]
    Idle,
    /// An edge or panel needs this grid once the monitor pictures settle.
    Waiting(Rect),
    /// GPU read-back in flight, started lazily on the first hover/drag.
    Reading(LumaReadback),
    /// 1-byte/px luma grid ready in CPU memory, anchored at `MagneticState::origin`.
    Ready(Arc<LumaGrid>),
    /// Read-back failed; window-rect snapping continues without retrying.
    Failed,
}

/// Why [`State::magnetic_snap_point`] is being evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SnapTrigger {
    /// A real pointer move during drag/resize: updates speed history and obeys the speed gate.
    Move,
    /// Modifier state changed mid-drag without moving the pointer (e.g. Ctrl pressed/released):
    /// does not inject a synthetic move sample into [`SnapGate`].
    Recheck,
    /// Mouse button released: ignores speed, still respects Ctrl and arrow-nudge bypasses.
    Release,
}

/// Acquire reach when hovering before a drag to catch start corners/edges, in DIPs.
const START_SNAP_REACH_DIP: f32 = 5.0;
/// Sticky release reach once locked onto a start corner/edge while hovering, in DIPs.
const START_SNAP_RELEASE_DIP: f32 = 7.0;
/// Acquire reach during a drag or handle resize, in DIPs (slightly less aggressive than
/// `SNAP_REACH_DIP` so stray UI lines do not grab mid-drag).
const DRAG_SNAP_REACH_DIP: f32 = 5.0;
/// Sticky release reach once locked onto an edge during a drag or handle resize, in DIPs.
const DRAG_SNAP_RELEASE_DIP: f32 = 6.5;
/// Hover pointer speed above which pre-drag snapping stays disengaged so normal sweeps across
/// the screen never catch on edges, in DIPs per second.
const HOVER_SNAP_SPEED_DIP_PER_S: f32 = 450.0;
/// Distance the pointer must move away from a detented corner before that corner can trigger
/// the one-shot magnetic detent again, in DIPs.
const DETENT_REARM_DIP: f32 = 12.0;
/// Minimum interval between one-shot corner detents so closely packed corners never ping-pong.
const DETENT_COOLDOWN: Duration = Duration::from_millis(200);

/// Smooth 240 Hz animation state for the pre-drag magnetic corner viewfinder (native
/// hardware cursor stays untouched and 0-latency at all times).
pub(super) struct HoverVisual {
    /// Smoothly gliding viewfinder position in virtual-desktop subpixels.
    pos: PointF,
    /// Its flight to the corner of `ghost`: where `pos` comes from.
    flight: Flight,
    /// Last stepped timestamp for frame-rate-independent smoothing.
    last_step: Instant,
    /// Viewfinder visibility (`0.0` hidden .. `1.0` fully closed-in and opaque).
    presence: f32,
    /// Last locked point-mode guides (kept while dissolving out on release).
    ghost: SnapGuides,
    /// True while dissolving out after breaking free from the snap.
    releasing: bool,
}

/// Smooth 240 Hz fade state for active drag/resize magnetic edge guides.
pub(super) struct DragVisual {
    /// Last stepped timestamp.
    last_step: Instant,
    /// Luminous edge glow visibility (`0.0` hidden .. `1.0` full).
    presence: f32,
    /// Last snapped drag guides (kept briefly while dissolving out on unsnap).
    ghost: SnapGuides,
    /// True while dissolving out after unsnapping mid-drag.
    releasing: bool,
}

/// Per-session state for opt-in magnetic edge snapping (`[screenshots] magnetic_edges`).
#[derive(Default)]
pub(super) struct MagneticState {
    #[cfg(test)]
    pub(super) search_both: bool,
    pub(super) gate: SnapGate,
    /// Separate hover speed gate so fast cursor sweeps before clicking never catch on edges.
    pub(super) hover_gate: SnapGate,
    pub(super) pixels: MagneticPixels,
    /// Shared by cards and panels, even when snapping started the read.
    pub(super) pixel_wake: Option<snip_capture::Wake>,
    /// Reusable luma byte buffer within the session so `take_clean` invalidation avoids
    /// re-faulting 8.3 MB at 4K; dropped when the session ends (zero idle memory).
    pub(super) spare_luma: Vec<u8>,
    pub(super) origin: Point,
    /// Desktop window rectangles cached once for this session so mouse moves do not allocate;
    /// from `zone_start` on, the zones of the window under the pointer ([`zones`]).
    pub(super) window_rects: Vec<Rect>,
    /// Where the zones' rectangles begin in `window_rects`, once there are any.
    pub(super) zone_start: Option<usize>,
    /// True when window rects were deferred past Frame 1 and must be populated lazily.
    pub(super) rects_deferred: bool,
    pub(super) guides: Option<SnapGuides>,
    /// Active smooth hover viewfinder state for pre-drag start-corner snapping.
    pub(super) hover_visual: Option<HoverVisual>,
    /// Active smooth fade state for drag/resize edge snapping.
    pub(super) drag_visual: Option<DragVisual>,
    /// Corner most recently pulled onto by the one-shot magnetic detent: never fires again for
    /// this corner until the pointer leaves past [`DETENT_REARM_DIP`], so moving away is free.
    pub(super) detented_corner: Option<Point>,
    /// Timestamp of the last one-shot detent pull (prevents ping-pong on adjacent corners).
    pub(super) last_detent: Option<Instant>,
    /// Expected synthetic `WM_MOUSEMOVE` coordinate from our own `move_cursor` call so it is
    /// not counted as user pointer speed.
    pub(super) synthetic_move: Option<Point>,
    /// When a snapped axis last newly landed, driving the brief lock-in pulse.
    pub(super) pulse_since: Option<Instant>,
    /// Last snapped `(x, y)` coordinates, so only a new lock triggers a pulse.
    pub(super) last_snapped: (Option<i32>, Option<i32>),
    /// Last raw pointer position processed during a drag, so `catch_up_pointer` does not
    /// treat a snapped corner as a new mouse move.
    pub(super) last_raw: Option<Point>,
}

impl MagneticState {
    fn note_lock(&mut self, guides: Option<SnapGuides>, now: Instant) -> bool {
        let snapped = guides.map_or((None, None), |g| (g.x, g.y));
        let locked = (snapped.0.is_some() && snapped.0 != self.last_snapped.0)
            || (snapped.1.is_some() && snapped.1 != self.last_snapped.1);
        if locked {
            self.pulse_since = Some(now);
        }
        self.last_snapped = snapped;
        let changed = self.guides != guides || locked;
        self.guides = guides;
        changed
    }

    pub(super) fn for_windows(
        windows: &[WindowInfo],
        layout: &Layout,
        rects_deferred: bool,
    ) -> Self {
        let mut window_rects: Vec<Rect> = windows.iter().map(|w| w.bounds).collect();
        window_rects.extend(layout.monitors().iter().map(|m| m.bounds));
        Self {
            window_rects,
            rects_deferred,
            ..Self::default()
        }
    }

    pub(super) fn ensure_window_rects(
        &mut self,
        layout: &Layout,
        test_mode: bool,
        snapshot_windows: fn() -> Vec<WindowInfo>,
    ) {
        if !self.rects_deferred {
            return;
        }
        let rects = if test_mode {
            snapshot_windows().into_iter().map(|w| w.bounds).collect()
        } else {
            window_rects_snapshot()
        };
        self.set_window_rects(rects, layout);
    }

    fn set_window_rects(&mut self, mut rects: Vec<Rect>, layout: &Layout) {
        let zones = self
            .zone_start
            .map(|start| &self.window_rects[start.min(self.window_rects.len())..]);
        if let Some(zones) = zones {
            rects.reserve(layout.monitors().len() + zones.len());
        }
        rects.extend(layout.monitors().iter().map(|m| m.bounds));
        if let Some(zones) = zones {
            self.zone_start = Some(rects.len());
            rects.extend_from_slice(zones);
        }
        self.window_rects = rects;
        self.rects_deferred = false;
    }

    /// The zones of the window under the pointer become snap targets in place of the last
    /// window's; the room they took is kept, so this allocates only to grow it.
    pub(super) fn set_zone_rects(&mut self, zones: impl Iterator<Item = Rect>) {
        let start = *self.zone_start.get_or_insert(self.window_rects.len());
        self.window_rects.truncate(start);
        self.window_rects.extend(zones);
    }

    pub(super) fn start_pixels(&mut self, frozen: &Frozen, bounds: Rect) {
        if !matches!(
            self.pixels,
            MagneticPixels::Idle | MagneticPixels::Waiting(_)
        ) {
            return;
        }
        if frozen.clean_pending_in(bounds) {
            self.pixels = MagneticPixels::Waiting(bounds);
            return;
        }
        self.origin = Point {
            x: bounds.left,
            y: bounds.top,
        };
        let reuse = std::mem::take(&mut self.spare_luma);
        self.pixels = match start_luma_read(frozen, bounds, reuse) {
            Ok(mut readback) => {
                if let Some(wake) = &self.pixel_wake {
                    readback.wake_with(wake.clone());
                }
                MagneticPixels::Reading(readback)
            }
            Err(e) => {
                warn!("magnetic edges: cannot read frozen screen back: {e}");
                MagneticPixels::Failed
            }
        };
    }

    pub(super) fn invalidate_pixels(&mut self) {
        match std::mem::take(&mut self.pixels) {
            MagneticPixels::Reading(rb) => {
                let buf = rb.into_buffer();
                if !buf.is_empty() {
                    self.spare_luma = buf;
                }
            }
            MagneticPixels::Ready(grid) => {
                if let Ok(grid) = Arc::try_unwrap(grid)
                    && !grid.luma.is_empty()
                {
                    self.spare_luma = grid.luma;
                }
            }
            // A partial reply can leave the grid waiting for another monitor.
            other => self.pixels = other,
        }
    }

    pub(super) fn poll_pixels(&mut self, wait: bool) {
        if let MagneticPixels::Reading(readback) = &mut self.pixels {
            let outcome = if wait {
                readback.wait().map(Some)
            } else {
                readback.poll()
            };
            match outcome {
                Ok(Some(grid)) => self.pixels = MagneticPixels::Ready(Arc::new(grid)),
                Ok(None) => {}
                Err(e) => {
                    warn!("magnetic edges: pixel read-back failed: {e}");
                    self.pixels = MagneticPixels::Failed;
                }
            }
        }
    }

    pub(super) fn ready_luma(&self) -> Option<&LumaGrid> {
        match &self.pixels {
            MagneticPixels::Ready(g) => Some(g),
            MagneticPixels::Idle
            | MagneticPixels::Waiting(_)
            | MagneticPixels::Reading(_)
            | MagneticPixels::Failed => None,
        }
    }

    /// Hover and mouse-down must agree on the start corner. Keep each axis inside its
    /// release distance and probe for the other from the held edge.
    fn start_guides(&self, raw: Point, scale: u32, acquire_px: i32) -> SnapGuides {
        let release_px = dip_to_px(START_SNAP_RELEASE_DIP, scale).max(acquire_px);
        let sample_len_px = dip_to_px(SAMPLE_LEN_DIP, scale).max(1);
        let prev_hover = self.guides.filter(|g| g.is_point());
        let keep_x = prev_hover
            .and_then(|g| g.x.map(|x| (x, g.dir[0])))
            .filter(|&(x, _)| x.abs_diff(raw.x) <= release_px.unsigned_abs());
        let keep_y = prev_hover
            .and_then(|g| g.y.map(|y| (y, g.dir[1])))
            .filter(|&(y, _)| y.abs_diff(raw.y) <= release_px.unsigned_abs());

        let (sx, sy, dir_x, dir_y) = if let (Some((x, dx)), Some((y, dy))) = (keep_x, keep_y) {
            (Some(x), Some(y), dx, dy)
        } else {
            let probe = Point {
                x: keep_x.map_or(raw.x, |(x, _)| x),
                y: keep_y.map_or(raw.y, |(y, _)| y),
            };
            let origin = self.origin;
            let luma = self.ready_luma();
            let result = snap_start_point(
                probe,
                acquire_px,
                sample_len_px,
                &self.window_rects,
                |x, y| {
                    let g = luma?;
                    g.sample(x.checked_sub(origin.x)?, y.checked_sub(origin.y)?)
                },
            );
            let (sx, dir_x) = match keep_x {
                Some((x, dx)) => (Some(x), if dx != 0 { dx } else { result.dir_x }),
                None => (result.x, result.dir_x),
            };
            let (sy, dir_y) = match keep_y {
                Some((y, dy)) => (Some(y), if dy != 0 { dy } else { result.dir_y }),
                None => (result.y, result.dir_y),
            };
            (sx, sy, dir_x, dir_y)
        };
        let snapped_pt = Point {
            x: sx.unwrap_or(raw.x),
            y: sy.unwrap_or(raw.y),
        };
        SnapGuides {
            corner: snapped_pt,
            anchor: snapped_pt,
            x: sx,
            y: sy,
            pulse: 0,
            fade: 255,
            pos_qpx: None,
            dir: [dir_x, dir_y],
            tether: None,
        }
    }

    pub(super) fn end_drag(&mut self) {
        self.gate.end_drag();
        self.guides = None;
        self.hover_visual = None;
        self.drag_visual = None;
        self.synthetic_move = None;
        self.pulse_since = None;
        self.last_snapped = (None, None);
        self.last_raw = None;
    }

    /// Advances smooth 240 Hz animations for both the pre-drag corner viewfinder and active
    /// drag-edge glow at `now`. Returns `true` while still animating and needing another
    /// compositor frame.
    pub(super) fn step_visuals(&mut self, now: Instant, animations: bool) -> bool {
        let mut moving = false;

        let mut faded_out =
            |last_step: &mut Instant, presence: &mut f32, releasing: bool, landed: bool| {
                let dt = now
                    .saturating_duration_since(*last_step)
                    .as_secs_f32()
                    .min(0.05);
                *last_step = now;
                if !animations {
                    *presence = 1.0;
                    return releasing;
                }
                if releasing {
                    *presence = (*presence - dt / FADE_S).max(0.0);
                    if *presence <= 0.002 {
                        return true;
                    }
                    moving = true;
                } else {
                    *presence = (*presence + dt / FADE_S).min(1.0);
                    if landed && *presence >= 0.998 {
                        *presence = 1.0;
                    } else {
                        moving = true;
                    }
                }
                false
            };
        if let Some(vis) = &mut self.hover_visual {
            if animations {
                vis.pos = vis.flight.at(now);
            } else if !vis.releasing {
                vis.pos = PointF {
                    x: vis.ghost.corner.x as f32,
                    y: vis.ghost.corner.y as f32,
                };
            }
            let landed = animations && !vis.releasing && vis.flight.landed(now);
            if faded_out(&mut vis.last_step, &mut vis.presence, vis.releasing, landed) {
                self.hover_visual = None;
            }
        }
        if let Some(vis) = &mut self.drag_visual
            && faded_out(&mut vis.last_step, &mut vis.presence, vis.releasing, true)
        {
            self.drag_visual = None;
        }

        moving
    }

    /// Builds the render-ready [`SnapGuides`] snapshot at `now`.
    pub(super) fn view_guides(
        &self,
        now: Instant,
        raw_pointer: Option<Point>,
        animations: bool,
    ) -> Option<SnapGuides> {
        let pulse = self.pulse_u8(now, animations);
        if let Some(vis) = &self.drag_visual {
            let fade = (vis.presence * 255.0).round().clamp(0.0, 255.0) as u8;
            return (fade > 0).then_some(SnapGuides {
                pulse,
                fade,
                pos_qpx: None,
                dir: [0, 0],
                tether: None,
                ..vis.ghost
            });
        }
        if let Some(g) = self.guides
            && !g.is_point()
        {
            return Some(SnapGuides {
                pulse,
                fade: 255,
                pos_qpx: None,
                dir: [0, 0],
                tether: None,
                ..g
            });
        }
        if let Some(vis) = &self.hover_visual {
            let fade = (vis.presence * 255.0).round().clamp(0.0, 255.0) as u8;
            let pos_qpx = Some([
                (vis.pos.x * 4.0).round() as i32,
                (vis.pos.y * 4.0).round() as i32,
            ]);
            let tether = (!vis.releasing).then_some(raw_pointer).flatten();
            return (fade > 0).then_some(SnapGuides {
                pulse,
                fade,
                pos_qpx,
                tether,
                ..vis.ghost
            });
        }
        self.guides.map(|g| SnapGuides {
            pulse,
            fade: 255,
            pos_qpx: None,
            tether: None,
            ..g
        })
    }

    /// Quantized lock-in pulse strength (`0..=255`) at `now`.
    fn pulse_u8(&self, now: Instant, animations: bool) -> u8 {
        if !animations
            || (self.guides.is_none() && self.hover_visual.is_none() && self.drag_visual.is_none())
        {
            return 0;
        }
        let Some(since) = self.pulse_since else {
            return 0;
        };
        let elapsed_ms = now.saturating_duration_since(since).as_secs_f32() * 1000.0;
        if elapsed_ms >= SNAP_PULSE_MS {
            return 0;
        }
        let rem = 1.0 - elapsed_ms / SNAP_PULSE_MS;
        (rem * rem * 255.0).round().clamp(0.0, 255.0) as u8
    }

    /// Whether the lock-in pulse is still animating at `now`.
    pub(super) fn pulse_running(&self, now: Instant, animations: bool) -> bool {
        self.pulse_u8(now, animations) > 0
    }
}

impl State {
    /// Populates deferred magnetic window rectangles once, skipping window-title queries.
    pub(super) fn ensure_magnetic_rects(&mut self) {
        if self.magnetic_edges
            && let Some(s) = &mut self.session
        {
            s.magnetic
                .ensure_window_rects(&self.layout, self.test_mode, self.snapshot_windows);
        }
    }

    /// Records an arrow-key nudge to `to`: suppresses magnetic snapping until the pointer
    /// moves at least [`snip_geometry::NUDGE_RELEASE_DIP`], and clears any visible guides.
    pub(super) fn magnetic_nudged(&mut self, to: Point) {
        if !self.magnetic_edges {
            return;
        }
        let had_guides = if let Some(s) = &mut self.session {
            s.magnetic.gate.on_nudge(to);
            s.magnetic.last_raw = Some(to);
            s.magnetic.drag_visual = None;
            s.magnetic.hover_visual = None;
            s.magnetic.guides.take().is_some()
        } else {
            false
        };
        if had_guides {
            self.redraw();
        }
    }

    /// Applies opt-in magnetic edge snapping to a selection drag or handle-resize pointer
    /// event at `raw`. Returns `(effective_point, guides_changed)`.
    ///
    /// Does nothing when `magnetic_edges` is off or outside `Mode::Rectangle`.
    pub(super) fn magnetic_snap_point(
        &mut self,
        raw: Point,
        trigger: SnapTrigger,
    ) -> (Point, bool) {
        if !self.magnetic_edges {
            return (raw, false);
        }
        let on_release = trigger == SnapTrigger::Release;
        let now = Instant::now();
        let scale = self.layout.nearest(raw).scale_percent;
        let Some(s) = &mut self.session else {
            return (raw, false);
        };
        if s.selection.mode() != Mode::Rectangle {
            let changed = s.magnetic.guides.take().is_some();
            return (raw, changed);
        }
        s.magnetic.last_raw = Some(raw);
        let ctrl_held = s.ctrl_by_hand(self.selection_magnifier, self.mouse_ctrl);
        match trigger {
            SnapTrigger::Move => s.magnetic.gate.record_move(raw, scale, now),
            SnapTrigger::Recheck | SnapTrigger::Release => {
                s.magnetic.gate.release_nudge_if_moved(raw, scale);
            }
        }
        if !s.magnetic.gate.allows_snap(ctrl_held, on_release, now) {
            let had_guides = s.magnetic.guides.take().is_some();
            s.magnetic.last_snapped = (None, None);
            if ctrl_held || on_release || !s.animations {
                let had_vis = s.magnetic.drag_visual.take().is_some();
                return (raw, had_guides || had_vis);
            }
            if let Some(vis) = &mut s.magnetic.drag_visual {
                vis.releasing = true;
                return (raw, true);
            }
            return (raw, had_guides);
        }
        let reach_px = dip_to_px(DRAG_SNAP_REACH_DIP, scale).max(1);
        let release_px = dip_to_px(DRAG_SNAP_RELEASE_DIP, scale).max(reach_px);
        let sample_len_px = dip_to_px(SAMPLE_LEN_DIP, scale).max(1);
        let dragging_anchor = s.selection.dragging_anchor();
        let adjusting = s.selection.adjusting_state();

        let (anchor, moving, x_span, y_span, moves_x, moves_y, guide_anchor, guide_corner_base) =
            if let Some(anchor) = dragging_anchor {
                let min = MIN_DRAG_PX.unsigned_abs();
                if anchor.x.abs_diff(raw.x) < min || anchor.y.abs_diff(raw.y) < min {
                    let keep_start_point = s.magnetic.guides.is_some_and(SnapGuides::is_point);
                    let changed = if keep_start_point {
                        false
                    } else {
                        s.magnetic.guides.take().is_some()
                    };
                    return (raw, changed);
                }
                let x_span = (anchor.y.min(raw.y), anchor.y.max(raw.y));
                let y_span = (anchor.x.min(raw.x), anchor.x.max(raw.x));
                (anchor, raw, x_span, y_span, true, true, anchor, raw)
            } else if let Some((handle, start, original)) = adjusting {
                if handle == Handle::Body {
                    let changed = s.magnetic.guides.take().is_some();
                    return (raw, changed);
                }
                let dx = raw.x.saturating_sub(start.x);
                let dy = raw.y.saturating_sub(start.y);
                let moves_w = matches!(handle, Handle::W | Handle::NW | Handle::SW);
                let moves_e = matches!(handle, Handle::E | Handle::NE | Handle::SE);
                let moves_n = matches!(handle, Handle::N | Handle::NW | Handle::NE);
                let moves_s = matches!(handle, Handle::S | Handle::SW | Handle::SE);
                let orig_r = original.right.saturating_sub(1);
                let orig_b = original.bottom.saturating_sub(1);
                let mx = if moves_w {
                    original.left.saturating_add(dx)
                } else if moves_e {
                    orig_r.saturating_add(dx)
                } else {
                    raw.x.clamp(original.left, orig_r)
                };
                let my = if moves_n {
                    original.top.saturating_add(dy)
                } else if moves_s {
                    orig_b.saturating_add(dy)
                } else {
                    raw.y.clamp(original.top, orig_b)
                };
                let ax = if moves_w { orig_r } else { original.left };
                let ay = if moves_n { orig_b } else { original.top };
                let x_span = if moves_n || moves_s {
                    (ay.min(my), ay.max(my))
                } else {
                    (original.top, orig_b)
                };
                let y_span = if moves_w || moves_e {
                    (ax.min(mx), ax.max(mx))
                } else {
                    (original.left, orig_r)
                };
                // For pure side-handle resizes (N/S or W/E), span the visual snap guide from one
                // corner of the snapped side to the other rather than stopping at the pointer's
                // mid-edge grab coordinate.
                let guide_corner_base = Point {
                    x: if moves_w || moves_e { mx } else { orig_r },
                    y: if moves_n || moves_s { my } else { orig_b },
                };
                (
                    Point { x: ax, y: ay },
                    Point { x: mx, y: my },
                    x_span,
                    y_span,
                    moves_w || moves_e,
                    moves_n || moves_s,
                    Point { x: ax, y: ay },
                    guide_corner_base,
                )
            } else {
                let changed = s.magnetic.guides.take().is_some();
                return (raw, changed);
            };

        let min = MIN_DRAG_PX.unsigned_abs();
        let prev_drag = s.magnetic.guides.filter(|g| !g.is_point());
        let keep_x = prev_drag
            .and_then(|g| g.x)
            .filter(|&x| moves_x && x.abs_diff(moving.x) <= release_px.unsigned_abs())
            .filter(|x| dragging_anchor.is_none() || x.abs_diff(anchor.x) >= min);
        let keep_y = prev_drag
            .and_then(|g| g.y)
            .filter(|&y| moves_y && y.abs_diff(moving.y) <= release_px.unsigned_abs())
            .filter(|y| dragging_anchor.is_none() || y.abs_diff(anchor.y) >= min);

        let (fresh_x, fresh_y) = if keep_x.is_some() && keep_y.is_some() {
            (None, None)
        } else {
            // Ensure pixel read-back is started lazily if not yet initiated.
            s.prepare_snap(&self.layout, self.test_mode, self.snapshot_windows);
            let origin = s.magnetic.origin;
            let luma = s.magnetic.ready_luma();
            // Only an axis the handle moves and no guide holds: the other's edge would be
            // thrown away below.
            let axes = SnapAxes {
                x: moves_x && keep_x.is_none(),
                y: moves_y && keep_y.is_none(),
            };
            #[cfg(test)]
            let axes = if s.magnetic.search_both {
                SnapAxes::BOTH
            } else {
                axes
            };
            let result = snap_edges_on(
                axes,
                anchor,
                moving,
                x_span,
                y_span,
                reach_px,
                sample_len_px,
                &s.magnetic.window_rects,
                |x, y| {
                    let g = luma?;
                    g.sample(x.checked_sub(origin.x)?, y.checked_sub(origin.y)?)
                },
            );
            (result.x, result.y)
        };
        let sx = keep_x.or_else(|| {
            moves_x
                .then_some(fresh_x)
                .flatten()
                .filter(|x| dragging_anchor.is_none() || x.abs_diff(anchor.x) >= min)
        });
        let sy = keep_y.or_else(|| {
            moves_y
                .then_some(fresh_y)
                .flatten()
                .filter(|y| dragging_anchor.is_none() || y.abs_diff(anchor.y) >= min)
        });

        let effective = if dragging_anchor.is_some() {
            Point {
                x: sx.unwrap_or(raw.x),
                y: sy.unwrap_or(raw.y),
            }
        } else if let Some((handle, start, original)) = adjusting {
            let moves_w = matches!(handle, Handle::W | Handle::NW | Handle::SW);
            let moves_n = matches!(handle, Handle::N | Handle::NW | Handle::NE);
            let ex = match sx {
                Some(x) if moves_w => start.x.saturating_add(x.saturating_sub(original.left)),
                Some(x) => start
                    .x
                    .saturating_add(x.saturating_sub(original.right.saturating_sub(1))),
                None => raw.x,
            };
            let ey = match sy {
                Some(y) if moves_n => start.y.saturating_add(y.saturating_sub(original.top)),
                Some(y) => start
                    .y
                    .saturating_add(y.saturating_sub(original.bottom.saturating_sub(1))),
                None => raw.y,
            };
            Point { x: ex, y: ey }
        } else {
            raw
        };

        let new_guides = (!on_release && (sx.is_some() || sy.is_some())).then_some(SnapGuides {
            corner: Point {
                x: sx.unwrap_or(guide_corner_base.x),
                y: sy.unwrap_or(guide_corner_base.y),
            },
            anchor: guide_anchor,
            x: sx,
            y: sy,
            pulse: 0,
            fade: 255,
            pos_qpx: None,
            dir: [0, 0],
            tether: None,
        });
        if new_guides.is_none() {
            s.magnetic.pulse_since = None;
        }
        let mut changed = s.magnetic.note_lock(new_guides, now);

        if let Some(g) = new_guides {
            match &mut s.magnetic.drag_visual {
                Some(vis) => {
                    vis.ghost = g;
                    vis.releasing = false;
                }
                None => {
                    s.magnetic.drag_visual = Some(DragVisual {
                        last_step: now,
                        presence: if s.animations { 0.0 } else { 1.0 },
                        ghost: g,
                        releasing: false,
                    });
                    changed = true;
                }
            }
        } else if on_release || !s.animations {
            changed |= s.magnetic.drag_visual.take().is_some();
        } else if let Some(vis) = &mut s.magnetic.drag_visual {
            vis.releasing = true;
            changed = true;
        }
        (effective, changed)
    }

    /// Updates the pre-drag start-corner snap viewfinder while hovering before clicking down.
    /// The native hardware cursor is never hidden; the viewfinder smoothly closes onto the
    /// detected corner/edge and dissolves out when moving away.
    pub(super) fn magnetic_snap_hover(&mut self, raw: Point, allow: bool) -> bool {
        if !self.magnetic_edges {
            return false;
        }
        let now = Instant::now();
        let scale = self.layout.nearest(raw).scale_percent;
        let move_cursor = self.move_cursor;
        let Some(s) = &mut self.session else {
            return false;
        };
        let ctrl_held = s.ctrl_by_hand(self.selection_magnifier, self.mouse_ctrl);
        if !allow || ctrl_held {
            let changed =
                s.magnetic.guides.take().is_some() | s.magnetic.hover_visual.take().is_some();
            if changed {
                s.magnetic.pulse_since = None;
                s.magnetic.last_snapped = (None, None);
            }
            s.magnetic.synthetic_move = None;
            s.magnetic.hover_gate.end_drag();
            return changed;
        }
        let is_synthetic = s.magnetic.synthetic_move.take() == Some(raw);
        if !is_synthetic {
            s.magnetic.hover_gate.record_move(raw, scale, now);
        }
        let rearm_px = dip_to_px(DETENT_REARM_DIP, scale).max(1);
        if let Some(dc) = s.magnetic.detented_corner
            && (dc.x.abs_diff(raw.x) > rearm_px.unsigned_abs()
                || dc.y.abs_diff(raw.y) > rearm_px.unsigned_abs())
        {
            s.magnetic.detented_corner = None;
        }
        let fast = !is_synthetic
            && s.magnetic
                .hover_gate
                .speed_dip_per_s(now)
                .is_some_and(|v| v > HOVER_SNAP_SPEED_DIP_PER_S);
        if fast {
            let had_lock = s.magnetic.guides.take().is_some();
            s.magnetic.last_snapped = (None, None);
            if let Some(vis) = &mut s.magnetic.hover_visual {
                vis.releasing = true;
                return true;
            }
            return had_lock;
        }

        s.prepare_snap(&self.layout, self.test_mode, self.snapshot_windows);
        let acquire_px = dip_to_px(START_SNAP_REACH_DIP, scale).max(1);
        let guides = s.magnetic.start_guides(raw, scale, acquire_px);
        let (sx, sy) = (guides.x, guides.y);
        let snapped_pt = guides.corner;
        let new_guides = (sx.is_some() || sy.is_some()).then_some(guides);
        let mut changed = s.magnetic.note_lock(new_guides, now);

        // One-shot magnetic corner detent: when aiming slowly into a true 2-axis corner, pull
        // the real hardware crosshair onto that exact corner pixel ONCE so clicking nails it
        // cleanly. Never fires a second time for the same corner until the pointer moves past
        // `DETENT_REARM_DIP` away, so moving off the corner stays 100% free with zero fighting.
        let mut detent_to: Option<Point> = None;
        if sx.is_some()
            && sy.is_some()
            && snapped_pt != raw
            && s.activation == Activation::Focused
            && s.magnetic.detented_corner != Some(snapped_pt)
            && s.magnetic
                .last_detent
                .is_none_or(|t| now.saturating_duration_since(t) >= DETENT_COOLDOWN)
            && snapped_pt.x.abs_diff(raw.x) <= acquire_px.unsigned_abs()
            && snapped_pt.y.abs_diff(raw.y) <= acquire_px.unsigned_abs()
        {
            s.magnetic.detented_corner = Some(snapped_pt);
            s.magnetic.last_detent = Some(now);
            s.magnetic.synthetic_move = Some(snapped_pt);
            s.magnetic.hover_gate.begin_drag(snapped_pt, now);
            s.last_pointer = Some(snapped_pt);
            detent_to = Some(snapped_pt);
        }

        if let Some(g) = new_guides {
            match &mut s.magnetic.hover_visual {
                Some(vis) => {
                    vis.ghost = g;
                    // A locked axis flies to its new target, an unlocked one stays on the
                    // pointer 1:1 with zero lag.
                    vis.flight
                        .aim(g.corner, (g.x.is_some(), g.y.is_some()), now);
                    vis.releasing = false;
                    changed = true;
                }
                None => {
                    s.magnetic.hover_visual = Some(HoverVisual {
                        pos: PointF {
                            x: snapped_pt.x as f32,
                            y: snapped_pt.y as f32,
                        },
                        flight: Flight::new(snapped_pt, now),
                        last_step: now,
                        presence: if s.animations { 0.0 } else { 1.0 },
                        ghost: g,
                        releasing: false,
                    });
                    changed = true;
                }
            }
        } else if let Some(vis) = &mut s.magnetic.hover_visual {
            if s.animations {
                vis.releasing = true;
                changed = true;
            } else {
                s.magnetic.hover_visual = None;
                changed = true;
            }
        }
        if let Some(pt) = detent_to {
            move_cursor(pt);
            self.slow.gain.forget();
        }
        changed
    }

    /// Snaps the initial mouse-down anchor of a fresh rectangle selection when magnetic edges
    /// are enabled and Ctrl is not held, initializing drag gate state for the ensuing drag.
    pub(super) fn magnetic_snap_start(&mut self, raw: Point) -> Point {
        let snapped_pt = self.snap_start_corner(raw);
        if let Some(s) = &mut self.session {
            s.magnetic.gate.begin_drag(snapped_pt, Instant::now());
            s.magnetic.last_raw = Some(raw);
        }
        snapped_pt
    }

    /// Where a fresh rectangle's start corner at `raw` snaps to (`raw` itself with Ctrl
    /// held), its point guides set; the drag gate is left as it is. A press that held a lit
    /// zone takes it too once it turns into a drag ([`State::let_go_zone`]).
    pub(super) fn snap_start_corner(&mut self, raw: Point) -> Point {
        let scale = self.layout.nearest(raw).scale_percent;
        let bounds = self.layout.virtual_bounds();
        let ctrl_now = (self.ctrl_now)();
        self.mouse_ctrl = ctrl_now;
        let test_mode = self.test_mode;
        let Some(s) = &mut self.session else {
            return raw;
        };
        s.magnetic.hover_visual = None;
        s.magnetic.drag_visual = None;
        s.magnetic.synthetic_move = None;
        s.magnetic.hover_gate.end_drag();
        s.magnetic
            .ensure_window_rects(&self.layout, test_mode, self.snapshot_windows);
        if let Some(frozen) = s.frozen.as_ref() {
            s.magnetic.start_pixels(frozen, bounds);
        }
        let ctrl_held = ctrl_now || s.ctrl.held();
        if ctrl_held {
            s.magnetic.guides = None;
            s.magnetic.pulse_since = None;
            s.magnetic.last_snapped = (None, None);
            raw
        } else {
            // Poll without blocking the UI thread in live sessions (already finished if the
            // pointer hovered first); wait synchronously only in deterministic tests.
            s.magnetic.poll_pixels(test_mode);
            let acquire_px = dip_to_px(START_SNAP_REACH_DIP, scale).max(1);
            let guides = s.magnetic.start_guides(raw, scale, acquire_px);
            let (sx, sy) = (guides.x, guides.y);
            s.magnetic.guides = (sx.is_some() || sy.is_some()).then_some(guides);
            s.magnetic.last_snapped = (sx, sy);
            guides.corner
        }
    }

    /// Re-evaluates magnetic snapping at the last raw drag point (e.g. when Ctrl is pressed
    /// or released mid-drag or while hovering without moving the mouse), so the selection edge
    /// or start-corner preview releases from or lands on a border immediately.
    pub(super) fn refresh_magnetic_drag(&mut self) {
        if !self.magnetic_edges {
            return;
        }
        let (dragging, last_pointer) = match self.session.as_ref() {
            Some(s) if !s.is_picker() && s.selection.mode() == Mode::Rectangle => (
                (s.press == Some(Press::Selection))
                    .then_some(s.magnetic.last_raw)
                    .flatten(),
                (s.press.is_none()).then_some(s.last_pointer).flatten(),
            ),
            _ => return,
        };
        if let Some(raw) = dragging {
            let (effective, guides_changed) = self.magnetic_snap_point(raw, SnapTrigger::Recheck);
            let Some(s) = &mut self.session else { return };
            let outcome = s.selection.on_pointer(Pointer::Move(effective));
            match outcome {
                Outcome::None if guides_changed => self.redraw(),
                other => self.apply(other),
            }
        } else if let Some(p) = last_pointer {
            let allow = self.session.as_ref().is_some_and(|s| {
                !over_controls(s, p)
                    && !holds_back(s, p)
                    && (s.selection.region().is_none() || s.selection.press_restarts(p))
            });
            if self.magnetic_snap_hover(p, allow) {
                self.redraw();
            }
        }
    }
}
