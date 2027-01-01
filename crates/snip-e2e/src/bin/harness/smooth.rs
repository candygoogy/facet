//! `harness smooth`: how smoothly snip's overlay, toast and corner card move, in numbers
//! (`cargo xtask smooth`).
//!
//! Each scenario drives snip with injected input at a realistic rate (one pointer move per
//! millisecond along a straight line at a steady 500 or 4000 pixels per second; the `8k`
//! scenarios one per 125 µs, as a gaming mouse polled at 8 kHz; each sent as a mouse's
//! input is, [`snip_e2e::sys::mouse_move_to`], so it wakes snip as a real move does) while a
//! Desktop Duplication thread takes every frame Windows composes ([`Recorder`]). From the
//! frames' present times it counts **late frames**: gaps longer than 1.5 refresh intervals
//! while the scenario is changing the picture (while the pointer moves, or inside a burst of
//! changed frames for animations). Where the pointer moves less often than the display
//! refreshes (the `125` scenarios: a move every 8 ms on a 240 Hz display), the limit grows
//! by the refreshes the input itself leaves without news: `k + 0.5` intervals, `k` the
//! longest wait between the moves around the gap in refreshes, rounded up
//! (`snip_e2e::smooth::input_refreshes`); with a move at least once per refresh `k` is 1.
//! For drags it measures **input-to-display latency**: the frame's present time minus the
//! time the pointer first reached the position the frame's selection edge shows (found in
//! one row of pixels and, for rectangles, confirmed on a row just below it, see
//! `snip_e2e::smooth::confirmed`).
//!
//! Pass mark per scenario: no late frame, except at most one among the first two; latency
//! p95 at most two refresh intervals. A late frame after the first two counts only when
//! snip's side does not vouch against it, so the recorder and snip agree:
//!
//! - one the refresh grid shows as the recorder's stamp jitter alone (every refresh around
//!   it showed a new frame), or closed by a frame that changed nothing, is listed, not
//!   counted;
//! - so is one snip's own frame trace shows on time. The harness starts snip with
//!   `SNIP_FRAME_TRACE` naming a file in its scratch folder, so snip writes a line per frame
//!   its overlay presents (a drag of the selection, a markup stroke, a press on a control,
//!   and since 2026-12-11 with no button held too: snip-core's `frame_trace`), and reads it
//!   after the run; its times are QueryPerformanceCounter ticks, the recording's clock.
//!   Where every swap chain
//!   with a traced frame near the late gap shows, from its frame statistics, that across
//!   the gap (from one refresh before it to one after) each of snip's presents was shown
//!   exactly as many refreshes after the one before as their present times lie apart
//!   (rounded, at least 1), and no two lie further apart than the input allows (the `k` of
//!   the late-frame limit: 1 at 1000 moves a second, 2 at 125), the late frame is the
//!   recorder's alone (`snip_e2e::smooth::snip_on_time`). Every kind of frame of a window
//!   vouches alike: they share its swap chain. Where the trace has no frame near it
//!   (the windows of other programs, a pin's moves, or snip's own toast and card, which
//!   present nothing while they move) or cannot be
//!   trusted there (a refresh count that jumped, a present not traced or not known to be
//!   shown, a refresh interval over 10 % off), the frame counts.
//! - A late frame in a stall of the PC itself is not counted either when the trace shows
//!   snip presenting across it at the input's pace (`Pacing::excuse_input_stall`): a stall
//!   is one of the harness's `SendInput` calls taking over 1 ms. On the PC this was built on
//!   such calls came in bursts every ~4 s (2026-11-29), with the compositor skipping a
//!   refresh at the same moment; each move counts as sent when its call returned. Where
//!   the trace covers nothing (a pin's moves, the editor: `Kind::traced`), such a late
//!   frame is not counted when the gap is no longer than the stall plus a refresh
//!   (`Pacing::excuse_untraced_stall`), and is listed "(not counted: PC stall, no trace)".
//! - In the zones sweeps, a late frame is not counted when the trace shows snip presenting
//!   nothing between its last present before the gap and the one ending it, and that one
//!   came within 2 ms of the pointer crossing a window's edge (`Pacing::excuse_nothing_due`):
//!   the highlight's glide had landed and nothing changed until the pointer left. Listed
//!   "(not counted: nothing to show)".
//!
//! A gap closed by a frame that merged N presents (Desktop Duplication's
//! `AccumulatedFrames`) counts as N gaps of a Nth each: Windows showed every one of those
//! frames, the recorder only fetched the last. The Window sweeps, whose picture changes
//! only when the pointer enters another window, are judged by latency alone, with every
//! highlight change shown before the next. A change over the latency mark whose first
//! recorded frame merged presents (a present at every refresh since the frame before) is
//! judged from snip's frame trace (`snip_e2e::smooth::crossing_shown_by_trace`, since
//! 2026-12-13): it counts as shown at the first of those presents at or after the start of
//! snip's first frame begun at least 0.5 ms after the one that brought the new highlight was
//! handed to the compositor: its very next frame, unless that began sooner (a frame handed
//! over just before the compositor's tick misses it). Where the screen stood still before
//! the crossing, as before a sweep's first, it counts at the latest its first present can
//! have come. The trace has the frames that only commit the zone line and bands for this
//! (snip-core's `layers_only` rows). In the window
//! sweeps the recorder fetched no frame for ~10 ms now and then while snip committed each
//! of its frames on time, so a crossing shown a refresh after it was read a refresh late.
//! The judged time is never before snip's own frame was handed over, nor before the
//! compositor's next frame after it, so a late frame of snip's stays late. The exit code is
//! 0 only if every scenario passes.
//!
//! Beside the late frames the report counts **missed refreshes** on the refresh grid
//! (`snip_e2e::smooth::refresh_grid`), which stamp jitter alone does not make, and lists
//! the frames around each late or missed one; of a gap the input made `k` refreshes long,
//! `k - 1` empty refreshes had nothing new to show and are not missed. Missed refreshes do
//! not decide the pass.
//!
//! A second judge, shown and not judged until it has been seen beside an on-screen run:
//! snip's own `overlay drag` log line counts, from its swap chains' frame statistics after
//! each frame (`IDXGISwapChain::GetFrameStatistics`), the refreshes of the measured drag
//! that showed no new frame ([`snip_e2e::smooth::drag_log`]), beside its worst gap between
//! two frame signals. `--no-recorder` runs the drag scenarios with no recorder at all, so
//! these numbers show what the recorder's own load does to them.
//!
//! Zones in Rectangle mode light only once the pointer settles (`[screenshots] zones_light =
//! "settled"`, the default; snip-core's `zones.rs`). The `zones hover` sweeps run with
//! `"always"`, so they stay comparable with runs from before that setting. The `zones
//! settle` scenarios keep the default, at an office mouse's 125 moves a second: `fast`
//! travels at 1500 px/s and stops on one of the pattern's windows, `slow` travels there at
//! 1500 px/s and then creeps on at 125 px/s. Nothing may light while the pointer travels
//! fast; the first changed frame after it settles is the light, due the first light's rest
//! dwell (50 ms) after the last move, or its slow dwell (40 ms) after the pointer first
//! reads slow by its measure (path over the last 32 ms under 400 DIP/s, [`slowed_at`];
//! snip-core's `zones::FIRST_TUNE`). The delay passes from the dwell to two refreshes plus [`SETTLE_TOL_MS`]
//! after it ([`settle_window`]): the dwell's timer fires at its deadline, and the display
//! path (present, composition, scan-out, up to a refresh's wait) follows; the report gives
//! the excess over the dwell. The light's own frames are judged as any burst's.
//!
//! Every overlay opens focused, as in real use: the pattern's small focus window holds the
//! foreground (see the harness's `main.rs`), so snip does not take the pattern for a
//! full-screen program. The report shows how each scenario's overlays opened (snip's
//! `capture: overlay shown` lines); a scenario fails when one opened otherwise. With
//! `--unfocused` the pattern's main window holds the foreground and every overlay must open
//! without the focus, as over a full-screen program (what this harness measured earlier).
//!
//! Safety, as for the e2e run: everything happens over `pattern.exe`, checked before each
//! scenario; only hashes and selection spans of single rows are kept, no picture; snip runs
//! with its own scratch data folder and changes no Windows setting; the clipboard is put
//! back as it was; it refuses to run while another snip runs.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use snip_e2e::recorder::{Job, Probe, Recorder, Recording, Strip};
use snip_e2e::smooth::{
    self as an, DragLog, EdgeSpec, Grid, Mark, OverlayShown, Pacing, SlowStretch, Stats, TraceKind,
    TraceSession, TracedFrame, Transitions, longest, stats,
};
use snip_e2e::sys::{self, Qpc};
use snip_geometry::{Mode, Rect, dip_to_px};
use snip_render::{Bar, ControlId, FlyoutKind, ToolbarKind};

use super::{Args, Ctx};

/// The two pointer speeds, in pixels per second.
pub(super) const SLOW: f64 = 500.0;
pub(super) const FAST: f64 = 4000.0;
/// Pointer moves per second: most mice's 1 kHz, and a gaming mouse's 8 kHz.
pub(super) const MOUSE_RATE: f64 = 1000.0;
const GAMING_RATE: f64 = 8000.0;
/// An office mouse's 125 moves per second (a Logitech MX Master, say): with fewer moves than
/// refreshes, the display's refresh dropped in real use (2026-11-28) where 1 kHz kept it up.
const OFFICE_RATE: f64 = 125.0;
/// The speed of the drags that only set a scenario up.
pub(super) const SETUP_SPEED: f64 = 8000.0;
/// How long the overlay stays still after opening before the `after still` drags press.
const STILL_BEFORE_MS: u64 = 6000;
/// The `zones settle` scenarios' travel: well over the 600 px/s below which the first zone
/// could light (snip-core's `zones::FIRST_TUNE`, 400 DIP/s, at 150 %).
const SETTLE_FAST: f64 = 1500.0;
/// The `zones settle slow` creep, 1 px per move at 125 moves a second: under the 600 px/s
/// that read slow at 150 % (snip-core's `zones::FIRST_TUNE`, 400 DIP/s).
const SETTLE_SLOW: f64 = 125.0;
/// How far the creep goes, in ms: past the lens's slow span and its dwell.
const SETTLE_CREEP_MS: f64 = 400.0;
/// snip-core's first light (`zones::FIRST_TUNE`, the `loupe` pace's span) the light's
/// delay is judged by: the slow speed (DIP/s), the span it is measured over, the dwell
/// under it and the dwell at rest (ms).
const ZONES_SLOW_DIP_S: f64 = 400.0;
const ZONES_SLOW_SPAN_MS: f64 = 32.0;
const ZONES_DWELL_MS: f64 = 40.0;
const ZONES_REST_MS: f64 = 50.0;
/// What the light's delay may exceed the dwell by beyond two refreshes (ms).
const SETTLE_TOL_MS: f64 = 3.0;
/// The line snip logs once the Text extractor's scan is in, `words=false` when it found none.
const EXTRACTED: &[&str] = &["overlay: text extractor's scan done"];
/// How long the Text extractor's glow shows at least after a release; its "no text" card
/// slides in then (snip-core's `GLOW_HELD`).
const GLOW_HELD_MS: u64 = 300;
/// How long the pointer stands still at the end of a measured drag, for the calibration.
const HOLD_MS: f64 = 150.0;
/// How far below the probe row a rectangle's edge is read again to confirm it, in DIPs:
/// past the outline's width and its dark band, so the two rows never lie on the same
/// horizontal line of the outline.
const BESIDE_DIP: f32 = 4.0;
/// How far apart, in DIPs, the two rows' edges may be and still agree: the vertical line's
/// dashes put the edge a pixel further on one row than on the other.
const BESIDE_TOL_DIP: f32 = 2.0;
const OVERLAY: &str = "snip-overlay";
const CARD: &str = "snip.preview";
const TOAST: &str = "snip.toast";
const PART: &str = "snip-e2e-pattern-part";
const PIN: &str = "snip.pin";
const ESC: u16 = 0x1B;

// ---------- Scenarios ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Entrance,
    /// The overlay opened in Window mode while the pointer moves, at an office mouse's
    /// rate, from one of the pattern's windows into the next: the highlight changes window
    /// during the entrance, as in real use.
    EntranceMoving,
    HoverBar,
    ModeMenu,
    NewSmall,
    NewLarge,
    ResizeCorner,
    ResizeEdge,
    MoveBody,
    BlurDrag,
    PenStroke,
    PenScribble,
    LineDrag,
    ExtractorDrag,
    RegionAfterStill,
    ExtractorAfterStill,
    ExtractorDuringCard,
    RegionSecondDrag,
    EscExit,
    Confirm,
    SecondCapture,
    Freeform,
    WindowSweep,
    /// Rectangle mode's zones: the pointer, no button held, across the pattern's windows
    /// (`zones_light = "always"`).
    ZonesHover,
    /// Rectangle mode's zones lit where the pointer settles (`zones_light = "settled"`):
    /// a fast approach that stops on one of the pattern's windows, or one that ends in a
    /// creep.
    ZonesSettle,
    /// The colour picker opened by its key (Win+Shift+C), the pointer across the screen.
    PickerMove,
    /// A pin (Ctrl+T on a selection) dragged by its body.
    PinDrag,
    /// A pin zoomed with Ctrl+wheel, in and out.
    PinZoom,
    /// A pen stroke across the picture of an editor opened from the corner card, its ink's
    /// tip followed as the overlay's pen stroke's is.
    EditorPen,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Entrance => "entrance",
            Kind::EntranceMoving => "entrance moving",
            Kind::HoverBar => "hover bar",
            Kind::ModeMenu => "mode menu",
            Kind::NewSmall => "new rect small",
            Kind::NewLarge => "new rect large",
            Kind::ResizeCorner => "resize corner",
            Kind::ResizeEdge => "resize edge",
            Kind::MoveBody => "move body",
            Kind::BlurDrag => "blur drag large",
            Kind::PenStroke => "pen stroke",
            Kind::PenScribble => "pen scribble",
            Kind::LineDrag => "shape drag line",
            Kind::ExtractorDrag => "extractor drag",
            Kind::RegionAfterStill => "region drag after still",
            Kind::ExtractorAfterStill => "extractor drag after still",
            Kind::ExtractorDuringCard => "extractor drag during no-text card",
            Kind::RegionSecondDrag => "region second drag",
            Kind::EscExit => "esc exit",
            Kind::Confirm => "confirm toast card",
            Kind::SecondCapture => "second capture",
            Kind::Freeform => "freeform large",
            Kind::WindowSweep => "window sweep",
            Kind::ZonesHover => "zones hover",
            Kind::ZonesSettle => "zones settle",
            Kind::PickerMove => "picker move",
            Kind::PinDrag => "pin drag",
            Kind::PinZoom => "pin zoom",
            Kind::EditorPen => "editor pen",
        }
    }

    fn mode(self) -> Mode {
        match self {
            Kind::Freeform => Mode::Freeform,
            Kind::WindowSweep | Kind::EntranceMoving => Mode::Window,
            _ => Mode::Rectangle,
        }
    }

    /// The most bursts of change a single animation may come in; more means it stalled.
    fn max_bursts(self) -> Option<usize> {
        match self {
            Kind::Entrance | Kind::EscExit => Some(1),
            _ => None,
        }
    }

    /// Whether the scenario has a speed.
    fn moves(self) -> bool {
        matches!(
            self,
            Kind::HoverBar
                | Kind::NewSmall
                | Kind::NewLarge
                | Kind::ResizeCorner
                | Kind::ResizeEdge
                | Kind::MoveBody
                | Kind::BlurDrag
                | Kind::PenStroke
                | Kind::PenScribble
                | Kind::LineDrag
                | Kind::ExtractorDrag
                | Kind::RegionAfterStill
                | Kind::ExtractorAfterStill
                | Kind::ExtractorDuringCard
                | Kind::RegionSecondDrag
                | Kind::Freeform
                | Kind::WindowSweep
                | Kind::ZonesHover
                | Kind::ZonesSettle
                | Kind::PickerMove
                | Kind::PinDrag
                | Kind::EditorPen
        )
    }

    /// When Rectangle mode's zones light (`[screenshots] zones_light`).
    fn zones_light(self) -> &'static str {
        match self {
            Kind::ZonesHover => "always",
            _ => "settled",
        }
    }

    /// Whether the scenario measures a drag of the selection or of a markup tool, which
    /// snip's log reports on (`overlay drag`).
    fn drags(self) -> bool {
        matches!(
            self,
            Kind::NewSmall
                | Kind::NewLarge
                | Kind::ResizeCorner
                | Kind::ResizeEdge
                | Kind::MoveBody
                | Kind::BlurDrag
                | Kind::PenStroke
                | Kind::PenScribble
                | Kind::LineDrag
                | Kind::ExtractorDrag
                | Kind::RegionAfterStill
                | Kind::ExtractorAfterStill
                | Kind::ExtractorDuringCard
                | Kind::RegionSecondDrag
                | Kind::Freeform
        )
    }

    /// Whether snip's frame trace covers what the scenario measures: not a pin's moves
    /// (the compositor's) nor the editor's frames, which only the overlay traces. Late
    /// frames in a stall of the PC are judged without the trace there
    /// ([`an::Pacing::excuse_untraced_stall`]).
    fn traced(self) -> bool {
        !matches!(self, Kind::PinDrag | Kind::PinZoom | Kind::EditorPen)
    }
}

#[derive(Debug, Clone, Copy)]
struct Scenario {
    kind: Kind,
    speed: f64,
    /// Pointer moves per second.
    rate: f64,
}

impl Scenario {
    fn name(&self) -> String {
        if !self.kind.moves() {
            return self.kind.label().to_owned();
        }
        let s = if self.speed <= SLOW { "slow" } else { "fast" };
        let rate = if self.rate > MOUSE_RATE {
            " 8k"
        } else if self.rate < MOUSE_RATE {
            " 125"
        } else {
            ""
        };
        format!("{} {s}{rate}", self.kind.label())
    }
}

/// Every scenario, in the order they run (grouped by mode, so the settings change seldom).
fn all_scenarios() -> Vec<Scenario> {
    let mut v = Vec::new();
    let one = |kind| Scenario {
        kind,
        speed: 0.0,
        rate: MOUSE_RATE,
    };
    let both = |v: &mut Vec<Scenario>, kind| {
        for speed in [SLOW, FAST] {
            v.push(Scenario {
                kind,
                speed,
                rate: MOUSE_RATE,
            });
        }
    };
    v.push(one(Kind::Entrance));
    both(&mut v, Kind::HoverBar);
    v.push(one(Kind::ModeMenu));
    for k in [
        Kind::NewSmall,
        Kind::NewLarge,
        Kind::ResizeCorner,
        Kind::ResizeEdge,
        Kind::MoveBody,
        Kind::BlurDrag,
        Kind::PenStroke,
        Kind::LineDrag,
        Kind::ExtractorDrag,
    ] {
        both(&mut v, k);
    }
    // A shaky pen: every few moves the stroke turns sharply (Direct2D tessellates such turns
    // slowly).
    v.push(Scenario {
        kind: Kind::PenScribble,
        speed: SLOW,
        rate: MOUSE_RATE,
    });
    // The overlay left still for a while before the press (the display may lower its
    // refresh meanwhile), slow as when lining a box up with text.
    for kind in [Kind::RegionAfterStill, Kind::ExtractorAfterStill] {
        v.push(Scenario {
            kind,
            speed: SLOW,
            rate: MOUSE_RATE,
        });
    }
    // A drag started while the previous drag's "no text" card is up, slow so that it runs
    // through the card's slide in, its hold and its leave.
    v.push(Scenario {
        kind: Kind::ExtractorDuringCard,
        speed: SLOW,
        rate: MOUSE_RATE,
    });
    // A second drag in the same overlay, after a first selection was made.
    v.push(Scenario {
        kind: Kind::RegionSecondDrag,
        speed: SLOW,
        rate: MOUSE_RATE,
    });
    // An office mouse moves the pointer only every other refresh or less.
    for kind in [
        Kind::NewLarge,
        Kind::RegionAfterStill,
        Kind::RegionSecondDrag,
        Kind::ExtractorDrag,
    ] {
        v.push(Scenario {
            kind,
            speed: SLOW,
            rate: OFFICE_RATE,
        });
    }
    // A gaming mouse wakes snip's loop several times per refresh.
    for kind in [Kind::NewLarge, Kind::ResizeCorner, Kind::PenStroke] {
        v.push(Scenario {
            kind,
            speed: FAST,
            rate: GAMING_RATE,
        });
    }
    v.push(one(Kind::EscExit));
    v.push(one(Kind::Confirm));
    v.push(one(Kind::SecondCapture));
    // Rectangle mode's newer parts: zones, the picker's key, pins, the editor's pen.
    both(&mut v, Kind::ZonesHover);
    for speed in [SETTLE_FAST, SETTLE_SLOW] {
        v.push(Scenario {
            kind: Kind::ZonesSettle,
            speed,
            rate: OFFICE_RATE,
        });
    }
    both(&mut v, Kind::PickerMove);
    both(&mut v, Kind::PinDrag);
    v.push(one(Kind::PinZoom));
    both(&mut v, Kind::EditorPen);
    both(&mut v, Kind::Freeform);
    v.push(Scenario {
        kind: Kind::EntranceMoving,
        speed: 0.0,
        rate: OFFICE_RATE,
    });
    both(&mut v, Kind::WindowSweep);
    v
}

/// The scenarios whose names contain one of `only` (`-` stands for a space); all without.
/// With `drags_only`, only those that measure a drag ([`Kind::drags`]).
fn chosen(only: &[String], drags_only: bool) -> Vec<Scenario> {
    all_scenarios()
        .into_iter()
        .filter(|s| !drags_only || s.kind.drags())
        .filter(|s| {
            only.is_empty()
                || only
                    .iter()
                    .any(|o| s.name().contains(&o.replace('-', " ").to_lowercase()))
        })
        .collect()
}

// ---------- Geometry ----------

/// Where everything is on the primary monitor.
pub(super) struct Geo {
    pub(super) p: Rect,
    pub(super) scale: u32,
    vb: Rect,
    pub(super) bar: Bar,
    /// Where the pointer waits when the overlay opens: away from the bar, the card and the
    /// pattern's extra windows.
    pub(super) park: (i32, i32),
    /// The rows whose hashes tell which frames changed.
    rows: Vec<u32>,
    /// The pattern's extra windows (`pattern.exe --windows`), left to right.
    pub(super) parts: Vec<Rect>,
}

impl Geo {
    pub(super) fn new(ctx: &Ctx) -> Result<Geo, String> {
        let primary = ctx.primary().clone();
        let p = primary.bounds;
        if p.left != 0 || p.top != 0 {
            return Err(format!("the primary monitor is at {p:?}, not at 0,0"));
        }
        let scale = primary.scale_percent;
        let bar = super::capture_bar_model(&primary);
        let px = |dip: f32| dip_to_px(dip, scale);
        let (w, h) = (p.width() as i32, p.height() as i32);
        if w < 1200 || h < 800 {
            return Err(format!("the primary monitor is only {w}x{h}"));
        }
        let mut rows: Vec<u32> = (1..20).map(|k| (h * k / 20) as u32).collect();
        let centre = |r: Rect| ((r.top + r.bottom) / 2) as u32;
        rows.push(centre(bar.rect));
        rows.push(centre(bar.menu.rect));
        rows.push(px(40.0) as u32);
        rows.push((h - px(80.0)) as u32);
        rows.push((h - px(160.0)) as u32);
        rows.retain(|&y| (y as i32) < h);
        rows.sort_unstable();
        rows.dedup();
        let mut parts: Vec<Rect> = sys::windows_of(ctx.pattern_pid.get(), PART)
            .into_iter()
            .filter_map(sys::window_rect)
            .map(|[left, top, right, bottom]| Rect {
                left,
                top,
                right,
                bottom,
            })
            .filter(|r| r.left >= p.left && r.right <= p.right)
            .collect();
        parts.sort_by_key(|r| r.left);
        Ok(Geo {
            p,
            scale,
            vb: ctx.virtual_bounds(),
            park: (px(60.0), h * 85 / 100),
            bar,
            rows,
            parts,
        })
    }

    pub(super) fn px(&self, dip: f32) -> i32 {
        dip_to_px(dip, self.scale)
    }

    /// Whether the pattern's green channel is high (150 to 245) on row `y`, so the dim
    /// shows clearly there.
    fn is_bright(&self, y: i32) -> bool {
        (150..=245).contains(&((y - self.vb.top) & 255))
    }

    /// The first bright row at or below `y`.
    fn bright_row(&self, y: i32) -> i32 {
        (y..y + 256).find(|r| self.is_bright(*r)).unwrap_or(y)
    }

    /// Where a selection may start: below the bar and its menu.
    pub(super) fn top_min(&self) -> i32 {
        self.bar.rect.bottom.max(self.bar.menu.rect.bottom) + self.px(24.0)
    }

    /// A box `w` by `h` (shrunk to fit) from `x`, whose top lies `offset` above a bright
    /// row: the corners and the row.
    fn boxed(&self, x: i32, w: i32, h: i32, offset: i32) -> ((i32, i32), (i32, i32), i32) {
        let m = self.px(40.0);
        let row = self.bright_row(self.top_min() + offset);
        let top = row - offset;
        let w = w.min(self.p.right - m - x);
        let h = h.min(self.p.bottom - m - top);
        ((x, top), (x + w, top + h), row)
    }

    pub(super) fn margin(&self) -> i32 {
        self.px(40.0)
    }

    fn control(&self, id: ControlId) -> Option<(i32, i32)> {
        self.bar.controls.iter().find(|c| c.id == id).map(|c| {
            (
                (c.rect.left + c.rect.right) / 2,
                (c.rect.top + c.rect.bottom) / 2,
            )
        })
    }
}

// ---------- Input ----------

/// One step of scripted input.
#[derive(Debug, Clone, Copy)]
pub(super) enum Step {
    /// To this point at this speed, at the rate given to [`play`].
    Move((i32, i32), f64),
    /// As [`Step::Move`], each move set off up or down by up to this many pixels, to and fro
    /// every [`WOBBLE_MOVES`] moves: a shaky hand, whose stroke turns sharply at each end.
    Wobble((i32, i32), f64, i32),
    /// Stand still this many ms.
    Hold(f64),
    Down,
    Up,
}

/// What was sent: every move with its time (when its `SendInput` call returned: the move
/// exists for snip only from then), each Move step's range of moves, each hold.
#[derive(Debug, Default)]
pub(super) struct Played {
    pub(super) moves: Vec<(i64, i32, i32)>,
    pub(super) segments: Vec<(usize, usize)>,
    holds: Vec<(i64, i64, (i32, i32))>,
    /// When each move's `SendInput` call began (ticks): one slow to return (another
    /// program's mouse hook, the harness's thread put aside) delivers its move late, and the
    /// judge takes the pointer's pace from the returns.
    called: Vec<i64>,
}

/// Plays `steps` from `from`, the moves `rate` per second (busy-waiting between them).
pub(super) fn play(clock: &Qpc, from: (i32, i32), steps: &[Step], rate: f64) -> Played {
    let mut out = Played::default();
    let mut at = from;
    let interval_ms = 1000.0 / rate;
    for step in steps {
        match *step {
            Step::Move(to, speed) | Step::Wobble(to, speed, _) => {
                let amp = match *step {
                    Step::Wobble(_, _, amp) => amp,
                    _ => 0,
                };
                let path: Vec<(i32, i32)> = an::steady_path(at, to, speed, rate)
                    .into_iter()
                    .enumerate()
                    .map(|(i, (x, y))| (x, y + wobble(i, amp)))
                    .collect();
                let start = out.moves.len();
                let t0 = clock.now();
                for (i, &(x, y)) in path.iter().enumerate() {
                    sys::wait_until(clock, t0 + clock.ticks(interval_ms * (i as f64 + 1.0)));
                    out.called.push(clock.now());
                    sys::mouse_move_to(x, y);
                    out.moves.push((clock.now(), x, y));
                }
                out.segments.push((start, out.moves.len()));
                at = to;
            }
            Step::Hold(hold) => {
                let t0 = clock.now();
                sys::wait_until(clock, t0 + clock.ticks(hold));
                out.holds.push((t0, clock.now(), at));
            }
            Step::Down => {
                sys::left_button(true);
                std::thread::sleep(Duration::from_millis(15));
            }
            Step::Up => {
                sys::left_button(false);
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
    out
}

/// How many moves a shaky hand's stroke takes one way ([`Step::Wobble`]).
const WOBBLE_MOVES: usize = 8;

/// How far the `i`th move of a [`Step::Wobble`] is set off: from `-amp` to `amp` and back, in
/// straight runs of [`WOBBLE_MOVES`] moves.
fn wobble(i: usize, amp: i32) -> i32 {
    if amp == 0 {
        return 0;
    }
    let n = WOBBLE_MOVES as f64;
    let phase = (i % (2 * WOBBLE_MOVES)) as f64;
    let up = if phase < n {
        phase / n
    } else {
        2.0 - phase / n
    };
    (f64::from(amp) * (2.0 * up - 1.0)).round() as i32
}

/// A move's `SendInput` call longer than this (ms) is a stall of the PC
/// ([`an::Pacing::excuse_input_stall`]).
const STALL_MS: f64 = 1.0;

/// How long the moves' `SendInput` calls took: the longest, and when each over 1 ms
/// returned (ms from `origin`).
fn send_input_note(clock: &Qpc, origin: i64, played: &Played) -> String {
    let took: Vec<(f64, f64)> = played
        .called
        .iter()
        .zip(&played.moves)
        .map(|(&c, m)| (clock.ms(c, m.0), clock.ms(origin, m.0)))
        .collect();
    let longest = took.iter().map(|t| t.0).fold(0.0, f64::max);
    let slow: Vec<String> = took
        .iter()
        .filter(|t| t.0 > 1.0)
        .map(|t| format!("{:.1} ms at {:.1}", t.0, t.1))
        .collect();
    format!(
        "SendInput: longest {longest:.2} ms; {} over 1 ms{}{}",
        slow.len(),
        if slow.is_empty() { "" } else { ": " },
        slow.join(", ")
    )
}

/// Puts on `out` what `played`'s moves met: the report's `SendInput` line, and the calls
/// over [`STALL_MS`] for the judge ([`an::Pacing::excuse_input_stall`]). With `paced`, the
/// picture follows the pointer (an edge, the colour picker's magnifier, a pin), and the
/// moves themselves are kept: the input's own pace sets the late-frame limit there
/// ([`an::input_refreshes`]). The bar's hover blends are animations, judged at the
/// display's pace whatever the moves did. Without these, the PC's input stalls (bursts
/// every ~4 s on the PC this was built on) left single late frames in the hover, picker
/// and pin scenarios unexplained in the report.
fn note_input(clock: &Qpc, out: &mut Outcome, played: &Played, paced: bool) {
    if paced {
        out.moves = played.moves.iter().map(|m| m.0).collect();
    }
    out.notes.push(send_input_note(clock, out.origin, played));
    let slow = clock.ticks(STALL_MS);
    out.stalls = played
        .called
        .iter()
        .zip(&played.moves)
        .filter(|(c, m)| m.0 - **c > slow)
        .map(|(&c, m)| (c, m.0))
        .collect();
}

/// When the pointer, moving along a row from x `start` through `moves` (`(t, x)`), crossed
/// any vertical boundary in `edges` (sorted, deduplicated virtual-desktop x coordinates).
fn edges_crossings(edges: &[i32], start: i32, moves: &[(i64, i32)]) -> Vec<i64> {
    if edges.is_empty() {
        return Vec::new();
    }
    let slot = |x: i32| edges.partition_point(|&e| e <= x);
    let mut last = slot(start);
    let mut out = Vec::new();
    for &(t, x) in moves {
        let now = slot(x);
        if now != last {
            out.push(t);
            last = now;
        }
    }
    out
}

/// Fallback crossings when the frame trace does not report actual target boundaries
/// (`highlight_left`/`highlight_right`): outer edges of `parts` plus `pattern_pixel`'s
/// 256-px vertical seams that `snip-capture`'s panel detector (`panels.rs`) can actually cut
/// (keeping the `48 * scale / 100` vertical cut margin and `80 * scale / 100` minimum span so
/// seams right next to a window edge, such as 1792 beside 1804 at 150%, are dropped).
fn zone_crossings(
    parts: &[Rect],
    origin_x: i32,
    scale: u32,
    start: i32,
    moves: &[(i64, i32, i32)],
) -> Vec<i64> {
    let margin = (48 * scale / 100) as i32;
    let min_span = (80 * scale / 100) as i32;
    let mut edges = Vec::new();
    for r in parts {
        edges.push(r.left);
        edges.push(r.right);
        let width = r.right - r.left;
        let height = r.bottom - r.top;
        if width < 2 * margin || height < min_span {
            continue;
        }
        let lo = r.left + margin;
        let hi = r.right - margin;
        let first_k = (lo - origin_x).div_euclid(256);
        let mut x = origin_x + first_k * 256;
        if x < lo {
            x += 256;
        }
        while x <= hi {
            edges.push(x);
            x += 256;
        }
    }
    edges.sort_unstable();
    edges.dedup();
    let xs: Vec<(i64, i32)> = moves.iter().map(|&(t, x, _)| (t, x)).collect();
    edges_crossings(&edges, start, &xs)
}

/// Crossings for a `ZonesHover` sweep: prefers the real vertical target boundaries recorded
/// in `trace` (`highlight_left`/`highlight_right`), falling back to `fallback` (from
/// [`zone_crossings`]) when the trace carries no target bounds.
fn trace_or_fallback_crossings(
    trace: &[TraceSession],
    sweep: Option<&(i32, Vec<(i64, i32)>)>,
    fallback: &[i64],
) -> Vec<i64> {
    let Some((start, moves)) = sweep else {
        return fallback.to_vec();
    };
    let mut edges: Vec<i32> = trace
        .iter()
        .flat_map(TraceSession::highlight_edges)
        .collect();
    edges.sort_unstable();
    edges.dedup();
    if edges.is_empty() {
        fallback.to_vec()
    } else {
        edges_crossings(&edges, *start, moves)
    }
}

/// Puts the pointer at `at` and lets the picture settle.
pub(super) fn place(at: (i32, i32), settle_ms: u64) {
    sys::move_to(at.0, at.1);
    std::thread::sleep(Duration::from_millis(settle_ms));
}

fn click(at: (i32, i32)) {
    place(at, 30);
    sys::left_button(true);
    std::thread::sleep(Duration::from_millis(40));
    sys::left_button(false);
}

// ---------- snip ----------

fn write_settings(ctx: &Ctx, mode: Mode, zones_light: &str) -> Result<(), String> {
    let mode = match mode {
        Mode::Rectangle => "rectangle",
        Mode::Window => "window",
        Mode::FullScreen => "full-screen",
        Mode::Freeform => "freeform",
    };
    // Each capture starts with Select: the tool one scenario chose (the pen) would carry
    // into the next, whose click on it would then open its flyout instead.
    let text = format!(
        "{}\
         [shortcuts]\ntake_print_screen = false\ntake_record_key = false\n\
         [screenshots]\nmode = \"{mode}\"\nquick_markup = true\nauto_save = false\n\
         folder = '{}'\npreview_seconds = 4\nsound = false\nstart_tool = \"select\"\n\
         zones_light = \"{zones_light}\"\n",
        snip_e2e::TEST_GENERAL_SETTINGS,
        ctx.shots.display()
    );
    ctx.apply_settings(text)
}

fn visible(pid: u32, class: &str) -> bool {
    sys::any_visible(pid, class)
}

/// Waits for the overlay, and unless `keep_card` the card and the toast, to be gone.
pub(super) fn wait_idle(pid: u32, keep_card: bool) {
    sys::wait_for(Duration::from_secs(7), || {
        !visible(pid, OVERLAY) && (keep_card || (!visible(pid, CARD) && !visible(pid, TOAST)))
    });
    std::thread::sleep(Duration::from_millis(150));
}

/// Opens the overlay with the pointer at the parking place and waits for its entrance.
pub(super) fn open_overlay(ctx: &Ctx, pid: u32, geo: &Geo) -> Result<(), String> {
    open_with(ctx, pid, geo, sys::press_win_shift_s)
}

/// [`open_overlay`] with the key `press` presses (Win+Shift+T: the Text extractor's).
fn open_with(ctx: &Ctx, pid: u32, geo: &Geo, press: fn(&Qpc) -> Option<i64>) -> Result<(), String> {
    place(geo.park, 60);
    ctx.ready_to_trigger()?;
    press(&ctx.clock).ok_or("the key press was refused")?;
    if !sys::wait_for(Duration::from_secs(2), || visible(pid, OVERLAY)) {
        // Whatever took the key instead (Windows' own Snipping Tool) closes with Esc.
        sys::press_key(ESC);
        return Err("the overlay did not appear".to_owned());
    }
    // The dim takes 341 ms.
    std::thread::sleep(Duration::from_millis(650));
    Ok(())
}

/// Closes the overlay if it is open: Esc, then the bar's Close button (also after closing
/// the mode menu). Returns how it closed; an error when it stays open.
pub(super) fn close_overlay(pid: u32, geo: &Geo) -> Result<Option<&'static str>, String> {
    if !visible(pid, OVERLAY) {
        return Ok(None);
    }
    let closed = || sys::wait_for(Duration::from_millis(1200), || !visible(pid, OVERLAY));
    sys::press_key(ESC);
    if closed() {
        return Ok(Some("Esc"));
    }
    let close = geo.control(ControlId::Close);
    let menu = geo.control(ControlId::ModeMenu);
    if let Some(c) = close {
        click(c);
        if closed() {
            return Ok(Some("the Close button"));
        }
    }
    if let (Some(m), Some(c)) = (menu, close) {
        click(m);
        std::thread::sleep(Duration::from_millis(300));
        click(c);
        if closed() {
            return Ok(Some("the mode button, then Close"));
        }
    }
    Err("the overlay does not close (Esc and the Close button did nothing)".to_owned())
}

/// Closes every pin of `pid`: Esc on each (a click on it first gives it the keys), then a
/// double-click; an error when one stays.
fn close_pins(pid: u32) -> Result<(), String> {
    let open = || {
        sys::windows_of(pid, PIN)
            .into_iter()
            .filter(|&h| sys::is_visible(h))
            .collect::<Vec<_>>()
    };
    for h in open() {
        let Some([l, t, r, b]) = sys::window_rect(h) else {
            continue;
        };
        let c = ((l + r) / 2, (t + b) / 2);
        click(c);
        std::thread::sleep(Duration::from_millis(100));
        sys::press_key(ESC);
        if !sys::wait_for(Duration::from_millis(800), || !sys::is_visible(h)) {
            click(c);
            click(c);
        }
    }
    if sys::wait_for(Duration::from_secs(2), || open().is_empty()) {
        Ok(())
    } else {
        Err("a pin stays open (Esc and a double-click did nothing)".to_owned())
    }
}

// ---------- One scenario ----------

/// How a scenario's frames are judged.
enum Judge {
    /// Late frames inside bursts of changed frames.
    Bursts,
    /// Late frames while the pointer moves, and the latency of a right edge (or a line's
    /// tip) that follows the pointer's x.
    Edge {
        /// The x of each move of the followed segment, with its time.
        injected: Vec<(i64, i32)>,
        /// The hold after it, and the x held.
        hold: Option<(i64, i64, i32)>,
        /// +1 when the edge moves right.
        direction: i32,
        /// Where the probe row starts.
        strip_x: u32,
        /// Whether the edge is read again on a row below the probe row ([`BESIDE_DIP`]).
        beside: bool,
    },
    /// Late frames inside bursts, no changed frame while the pointer travels fast, and the
    /// zone's light the lens's dwell after the pointer settles ([`settle`]).
    Settle {
        /// Every move, with its time.
        moves: Vec<(i64, i32, i32)>,
        /// The last move of the fast approach.
        fast_end: usize,
        /// Whether a creep follows it (the slow dwell), or the pointer stops (the rest's).
        creep: bool,
    },
    /// Late frames inside bursts, and the latency of the Window-mode highlight.
    Windows {
        /// The starting state before `expected[0]` (0: no extra window, k: window k).
        initial: usize,
        /// When the pointer entered each state (0: no extra window, k: window k).
        expected: Vec<(i64, usize)>,
        strip_x: u32,
        strip_w: u32,
    },
}

/// What one scenario recorded.
struct Outcome {
    scenario: Scenario,
    origin: i64,
    recording: Recording,
    /// While the pointer moved (for edge scenarios).
    motion: Vec<(i64, i64)>,
    /// When the pointer moved, every move (for edge scenarios): the input's own pace.
    moves: Vec<i64>,
    /// The moves' `SendInput` calls over [`STALL_MS`]: when each began and returned (ticks).
    stalls: Vec<(i64, i64)>,
    /// When the pointer crossed the edge of one of the pattern's windows (ticks; the zones
    /// sweeps): fallback when the trace does not carry target boundaries
    /// ([`an::Pacing::excuse_nothing_due`]).
    crossings: Vec<i64>,
    /// Start x and `(t, x)` moves of a `ZonesHover` sweep so real target boundaries from
    /// `trace` can compute exact crossings after the trace is loaded.
    zone_sweep: Option<(i32, Vec<(i64, i32)>)>,
    judge: Judge,
    notes: Vec<String>,
    error: Option<String>,
    /// Wall-clock span, for snip's log lines.
    wall: (f64, f64),
    /// The wall-clock time the measurement began, if it did.
    measured: Option<f64>,
    logs: Vec<String>,
    /// What snip logged about the last drag after the measurement began, if any.
    drag: Option<DragLog>,
    /// How each overlay shown during the scenario opened, from snip's log.
    opened: Vec<OverlayShown>,
    /// From before the scenario's first input to after its overlay closed (ticks).
    span: (i64, i64),
    /// The overlay sessions of snip's frame trace with a traced frame during `span`.
    trace: Vec<TraceSession>,
}

impl Outcome {
    fn new(scenario: Scenario) -> Outcome {
        Outcome {
            scenario,
            origin: 0,
            recording: Recording::default(),
            motion: Vec::new(),
            moves: Vec::new(),
            stalls: Vec::new(),
            crossings: Vec::new(),
            zone_sweep: None,
            judge: Judge::Bursts,
            notes: Vec::new(),
            error: None,
            wall: (sys::wall_clock(), 0.0),
            measured: None,
            logs: Vec::new(),
            drag: None,
            opened: Vec::new(),
            span: (0, 0),
            trace: Vec::new(),
        }
    }
}

/// The job for a scenario: the change rows, and the probe row `probe` (full width) if any.
fn job(ctx: &Ctx, geo: &Geo, probe: Option<(i32, EdgeSpec)>) -> Job {
    job_within(ctx, geo, probe, &[], (0, geo.p.width() as i32), &as_is)
}

/// The pixel of the pattern the screen shows at screen pixel `x`, `y`: its own (the pattern
/// itself, or the overlay's frozen picture of it, shown one to one).
fn as_is(x: i32, y: i32) -> (i32, i32) {
    (x, y)
}

/// [`job`] with the probe row only from `x0` to `x1`, and its runs found on the rows
/// `beside` too, over the same span; the probe rows expect the pattern's pixel `shows`
/// gives for each screen pixel.
fn job_within(
    ctx: &Ctx,
    geo: &Geo,
    probe: Option<(i32, EdgeSpec)>,
    beside: &[i32],
    (x0, x1): (i32, i32),
    shows: &dyn Fn(i32, i32) -> (i32, i32),
) -> Job {
    let w = geo.p.width();
    let mut strips: Vec<Strip> = geo.rows.iter().map(|&y| Strip::row(0, y, w)).collect();
    let mut row = |y: i32| {
        strips.push(Strip::row(x0 as u32, y as u32, (x1 - x0) as u32));
        let expected: Vec<[u8; 4]> = (x0..x1)
            .map(|x| {
                let (px, py) = shows(x, y);
                ctx.expected(px, py)
            })
            .collect();
        (strips.len() - 1, expected)
    };
    let probe = probe.map(|(y, spec)| {
        let (strip, expected) = row(y);
        Probe {
            strip,
            expected,
            spec,
            beside: beside.iter().map(|&y| row(y)).collect(),
        }
    });
    Job {
        strips,
        probe,
        ..Job::default()
    }
}

/// The blur's pixelated span: what it changed on the probe row.
fn changed_spec(geo: &Geo) -> EdgeSpec {
    EdgeSpec {
        mark: Mark::Changed,
        channel: 1,
        merge_gap: geo.px(3.0).max(3) as usize,
        min_len: geo.px(6.0).max(4) as usize,
    }
}

fn inside_spec(geo: &Geo) -> EdgeSpec {
    EdgeSpec {
        mark: Mark::Inside,
        channel: 1,
        merge_gap: geo.px(2.0).max(2) as usize,
        min_len: geo.px(8.0).max(4) as usize,
    }
}

fn line_spec(geo: &Geo) -> EdgeSpec {
    EdgeSpec {
        mark: Mark::Line,
        channel: 1,
        merge_gap: geo.px(3.0).max(3) as usize,
        min_len: geo.px(6.0).max(4) as usize,
    }
}

/// Where the editor shows its picture of the part captured: on screen at `shown`, the
/// `size` pixels whose top-left was screen pixel `from` when captured.
#[derive(Debug, Clone, Copy)]
struct EditorPicture {
    shown: Rect,
    from: (i32, i32),
    size: (i32, i32),
}

impl EditorPicture {
    /// The screen pixel, as captured, that the picture shows at screen pixel `x`, `y`: one
    /// to one at 100 %, scaled when the picture is fitted into the window.
    fn shows(&self, x: i32, y: i32) -> (i32, i32) {
        let s = self.shown;
        let scaled = |d: i32, size: i32, shown: u32| {
            (i64::from(d) * i64::from(size) / i64::from(shown.max(1))) as i32
        };
        (
            self.from.0 + scaled(x - s.left, self.size.0, s.width()),
            self.from.1 + scaled(y - s.top, self.size.1, s.height()),
        )
    }

    /// The probe row: the first screen row from the picture's middle down that shows a row
    /// of the pattern whose green is 197 (the pattern's top at `top`): far from the ink's
    /// (0x12), so the faintest edge of the ink differs from it, and 58 rows from where the
    /// green wraps round, so a row or two off still reads within [`an::CHANGED_BY`].
    fn probe_row(&self, top: i32) -> i32 {
        let s = self.shown;
        let (_, mid) = self.shows(s.left, (s.top + s.bottom) / 2);
        let want = mid + (197 - (mid - top)).rem_euclid(256);
        let (h, size) = (i64::from(s.height()), i64::from(self.size.1.max(1)));
        s.top + ((i64::from(want - self.from.1) * h + size - 1) / size) as i32
    }
}

/// The recording context of one scenario.
struct Run<'a> {
    ctx: &'a Ctx,
    pid: u32,
    geo: &'a Geo,
    /// `None` with `--no-recorder`: nothing is recorded, snip's log tells all.
    rec: Option<&'a Recorder>,
}

impl Run<'_> {
    fn begin(&self, out: &mut Outcome, job: Job) -> Result<(), String> {
        self.ctx.pattern_shown()?;
        if let Some(rec) = self.rec {
            rec.begin(job)?;
        }
        out.origin = self.ctx.clock.now();
        out.measured = Some(sys::wall_clock());
        Ok(())
    }

    fn end(&self, out: &mut Outcome, tail_ms: u64) -> Result<(), String> {
        std::thread::sleep(Duration::from_millis(tail_ms));
        if let Some(rec) = self.rec {
            out.recording = rec.end()?;
        }
        Ok(())
    }

    /// Makes a selected rectangle from `a` to `b` quickly (not measured).
    fn make_box(&self, a: (i32, i32), b: (i32, i32)) {
        place(a, 60);
        play(
            &self.ctx.clock,
            a,
            &[
                Step::Down,
                Step::Move(b, SETUP_SPEED),
                Step::Hold(60.0),
                Step::Up,
            ],
            MOUSE_RATE,
        );
        // The strip appears; the picture settles.
        std::thread::sleep(Duration::from_millis(400));
    }

    /// A drag from `a` along `steps` at the scenario's rate, following the right edge on
    /// row `row` during the first Move step, then holding.
    fn measured_drag(
        &self,
        out: &mut Outcome,
        a: (i32, i32),
        steps: &[Step],
        row: i32,
        spec: EdgeSpec,
        direction: i32,
    ) -> Result<(), String> {
        let w = self.geo.p.width() as i32;
        self.measured_drag_within(out, a, steps, (row, spec), direction, (0, w), &as_is)
    }

    /// [`Run::measured_drag`] with the edge found only from `x0` to `x1` on the row, which
    /// shows the pattern's pixels as `shows` gives them ([`job_within`]).
    #[allow(
        clippy::too_many_arguments,
        reason = "the drag, its probe row and what the row shows"
    )]
    fn measured_drag_within(
        &self,
        out: &mut Outcome,
        a: (i32, i32),
        steps: &[Step],
        (row, spec): (i32, EdgeSpec),
        direction: i32,
        (x0, x1): (i32, i32),
        shows: &dyn Fn(i32, i32) -> (i32, i32),
    ) -> Result<(), String> {
        place(a, 120);
        // A rectangle's edge is read again just below the probe row, on the pattern's
        // bright band (which runs on 95 rows below the first bright one).
        let below = row + self.geo.px(BESIDE_DIP).max(3);
        let beside = spec.mark == Mark::Inside
            && below < self.geo.p.height() as i32
            && self.geo.is_bright(below);
        let rows: &[i32] = if beside { &[below] } else { &[] };
        self.begin(
            out,
            job_within(self.ctx, self.geo, Some((row, spec)), rows, (x0, x1), shows),
        )?;
        let played = play(&self.ctx.clock, a, steps, out.scenario.rate);
        self.end(out, 250)?;
        let Some(&(s, e)) = played.segments.first() else {
            return Err("nothing was played".to_owned());
        };
        out.motion = played
            .segments
            .iter()
            .filter(|(s, e)| e > s)
            .map(|&(s, e)| (played.moves[s].0, played.moves[e - 1].0))
            .collect();
        note_input(&self.ctx.clock, out, &played, true);
        let injected = played.moves[s..e].iter().map(|m| (m.0, m.1)).collect();
        // The hold that follows the first segment.
        let seg_end = played.moves.get(e.wrapping_sub(1)).map_or(0, |m| m.0);
        let hold = played
            .holds
            .iter()
            .find(|h| h.0 >= seg_end)
            .map(|h| (h.0, h.1, h.2.0));
        out.judge = Judge::Edge {
            injected,
            hold,
            direction,
            strip_x: x0 as u32,
            beside,
        };
        Ok(())
    }

    /// Ctrl+U, then Pixelate in the Blur flyout, for a selection of `bounds`; the flyout
    /// closed again by a press inside the selection at `inside` (which does nothing else).
    fn choose_pixelate(&self, bounds: Rect, inside: (i32, i32)) -> Result<(), String> {
        let geo = self.geo;
        if !sys::press_ctrl(u16::from(b'U')) {
            return Err("Ctrl+U was refused".to_owned());
        }
        std::thread::sleep(Duration::from_millis(150));
        let monitor = snip_geometry::Monitor {
            id: snip_geometry::MonitorId(0),
            bounds: geo.p,
            scale_percent: geo.scale,
            hdr: false,
        };
        let button = markup_button(&monitor, bounds, ControlId::Blur)
            .ok_or("no Blur button on the toolbar")?;
        let centre = |r: Rect| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        click(centre(button));
        std::thread::sleep(Duration::from_millis(300));
        let f = snip_render::flyout(
            FlyoutKind::Blur,
            button,
            geo.p,
            geo.scale,
            &snip_draw::default_style(),
        );
        let pixelate = f
            .controls
            .iter()
            .find(|c| c.id == ControlId::BlurLookPixelate)
            .ok_or("no Pixelate in the Blur flyout")?
            .rect;
        click(centre(pixelate));
        std::thread::sleep(Duration::from_millis(200));
        click(inside);
        std::thread::sleep(Duration::from_millis(200));
        Ok(())
    }

    /// The Pen (`line` false) or the Line shape (`line` true) on the Quick markup toolbar,
    /// for a selection of `bounds`; the Shapes flyout closed again by a press inside the
    /// selection at `inside` (which does nothing else).
    fn choose_drawing_tool(
        &self,
        bounds: Rect,
        inside: (i32, i32),
        line: bool,
    ) -> Result<(), String> {
        let geo = self.geo;
        let monitor = snip_geometry::Monitor {
            id: snip_geometry::MonitorId(0),
            bounds: geo.p,
            scale_percent: geo.scale,
            hdr: false,
        };
        let id = if line {
            ControlId::Shapes
        } else {
            ControlId::Pen
        };
        let button = markup_button(&monitor, bounds, id).ok_or("no such button on the toolbar")?;
        let centre = |r: Rect| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        // The first click chooses the tool.
        click(centre(button));
        std::thread::sleep(Duration::from_millis(300));
        if line {
            // The second opens its flyout.
            click(centre(button));
            std::thread::sleep(Duration::from_millis(400));
            let f = snip_render::flyout(
                FlyoutKind::Shapes(snip_draw::ShapeKind::Rectangle),
                button,
                geo.p,
                geo.scale,
                &snip_draw::default_style(),
            );
            let item = f
                .controls
                .iter()
                .find(|c| c.id == ControlId::ShapeLine)
                .ok_or("no Line in the Shapes flyout")?
                .rect;
            click(centre(item));
            std::thread::sleep(Duration::from_millis(200));
            click(inside);
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    /// A pin of a 900 x 600 selection in the middle of the primary monitor (Ctrl+T), its
    /// entrance over; the pin's window rectangle.
    fn make_pin(&self) -> Result<Rect, String> {
        let (ctx, pid, geo) = (self.ctx, self.pid, self.geo);
        open_overlay(ctx, pid, geo)?;
        let w = geo.p.width() as i32;
        let (a, b, _) = geo.boxed(w / 2 - 450, 900, 600, 0);
        self.make_box(a, b);
        if !sys::press_ctrl(u16::from(b'T')) {
            return Err("Ctrl+T was refused".to_owned());
        }
        let pin = || {
            sys::windows_of(pid, PIN)
                .into_iter()
                .find(|&h| sys::is_visible(h))
        };
        if !sys::wait_for(Duration::from_secs(2), || pin().is_some()) {
            return Err("no pin appeared after Ctrl+T".to_owned());
        }
        std::thread::sleep(Duration::from_millis(600));
        let [left, top, right, bottom] = pin()
            .and_then(sys::window_rect)
            .ok_or("the pin has no rectangle")?;
        Ok(Rect {
            left,
            top,
            right,
            bottom,
        })
    }

    /// A pin ([`Run::make_pin`]) dragged by its body there and back, or zoomed with
    /// Ctrl+wheel in and out, notch by notch.
    fn pin_moves(&self, out: &mut Outcome, sc: Scenario) -> Result<(), String> {
        let geo = self.geo;
        let pin = self.make_pin()?;
        let c = ((pin.left + pin.right) / 2, (pin.top + pin.bottom) / 2);
        place(c, 200);
        self.begin(out, job(self.ctx, geo, None))?;
        if sc.kind == Kind::PinDrag {
            let dx = 600.min(geo.p.right - geo.margin() - pin.right).max(100);
            let steps = [
                Step::Down,
                Step::Move((c.0 + dx, c.1), sc.speed),
                Step::Move(c, sc.speed),
                Step::Hold(60.0),
                Step::Up,
            ];
            let played = play(&self.ctx.clock, c, &steps, sc.rate);
            let ended = self.end(out, 400);
            note_input(&self.ctx.clock, out, &played, true);
            return ended;
        } else {
            // As a hand turns a notched wheel: in, then out again.
            for notches in [1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1] {
                sys::ctrl_wheel(notches);
                std::thread::sleep(Duration::from_millis(80));
            }
        }
        self.end(out, 400)
    }

    /// Confirms a large selection, opens the corner card's Mark up, brings the editor in
    /// reach and chooses its Pen; the editor's window, and where it shows the picture.
    fn open_editor(&self) -> Result<(isize, EditorPicture), String> {
        let (ctx, pid, geo) = (self.ctx, self.pid, self.geo);
        open_overlay(ctx, pid, geo)?;
        let (a, b, _) = geo.boxed(geo.margin(), 2400, 1400, 0);
        self.make_box(a, b);
        let cards = ctx.log.mark();
        sys::press_enter();
        let card = super::hover_card(pid)?;
        let clicked = super::click_card(ctx, card, true, cards)?;
        let (h, _) = super::wait_for_editor(pid, "Untitled - Facet", clicked)?;
        let chosen = super::reach_editor(ctx, h).and_then(|()| {
            let (client, scale, row) = super::editor_row(ctx, h)?;
            let (x, y) = super::centre_of(super::row_button(&row, ControlId::Pen)?);
            super::click(x, y)?;
            // The selection's corners are both inside it.
            let size = (b.0 - a.0 + 1, b.1 - a.1 + 1);
            Ok(EditorPicture {
                shown: super::editor_picture(client, scale, size),
                from: a,
                size,
            })
        });
        match chosen {
            Ok(picture) => {
                std::thread::sleep(Duration::from_millis(300));
                Ok((h, picture))
            }
            Err(e) => {
                let _ = super::close_editor(pid, h);
                Err(e)
            }
        }
    }

    /// A pen stroke along a row of the editor's picture, measured as the overlay's pen
    /// stroke is: the ink's tip on that row follows the pointer, told from the pattern the
    /// picture shows there ([`EditorPicture::shows`]) as the overlay's is from the pattern.
    /// The press lands on the picture: beside it the pen draws nothing.
    ///
    /// Told by the ink's colour instead (2026-12-11), the tip's half-covered pixel counted
    /// only where the pattern under it lay close to the red: near the stroke's end, where
    /// the edge offset is calibrated, and almost nowhere before. The tip read a pixel short
    /// of the calibration all along, 2 ms more latency at 500 px/s than the overlay's.
    fn editor_stroke(
        &self,
        out: &mut Outcome,
        pic: EditorPicture,
        sc: Scenario,
    ) -> Result<(), String> {
        let geo = self.geo;
        let picture = pic.shown;
        let inset = geo.px(60.0);
        let edge = geo.px(8.0);
        let (left, right) = (picture.left.max(0), picture.right.min(geo.p.right));
        let row = pic.probe_row(geo.vb.top);
        let from = (left + inset, row);
        let to = (right - inset, row);
        if to.0 - from.0 < 400 || row <= 0 || row >= geo.p.bottom || row >= picture.bottom - edge {
            return Err(format!(
                "no room for the stroke on the picture: {picture:?}"
            ));
        }
        note_box(
            out,
            (picture.left, picture.top),
            (picture.right, picture.bottom),
        );
        let steps = [
            Step::Down,
            Step::Move(to, sc.speed),
            Step::Hold(HOLD_MS),
            Step::Up,
        ];
        self.measured_drag_within(
            out,
            from,
            &steps,
            (row, changed_spec(geo)),
            1,
            (left + edge, right - edge),
            &|x, y| pic.shows(x, y),
        )
    }

    fn scenario(&self, sc: Scenario, out: &mut Outcome) -> Result<(), String> {
        let (ctx, pid, geo) = (self.ctx, self.pid, self.geo);
        let clock = &ctx.clock;
        let m = geo.margin();
        let speed = sc.speed;
        match sc.kind {
            Kind::Entrance => {
                wait_idle(pid, false);
                place(geo.park, 100);
                ctx.ready_to_trigger()?;
                self.begin(out, job(ctx, geo, None))?;
                sys::press_win_shift_s(clock).ok_or("the key press was refused")?;
                self.end(out, 900)?;
                if !visible(pid, OVERLAY) {
                    out.notes.push("the overlay was not seen open".to_owned());
                }
            }
            Kind::EntranceMoving => {
                if geo.parts.len() < 2 {
                    return Err(format!(
                        "pattern.exe --windows shows {} extra windows",
                        geo.parts.len()
                    ));
                }
                wait_idle(pid, false);
                let (first, next) = (geo.parts[0], geo.parts[1]);
                let row = (first.top.max(next.top) + first.bottom.min(next.bottom)) / 2;
                // 40 DIPs inside the first window's right edge, on at 400 DIPs a second
                // for 320 DIPs: the key comes 30 ms after the pointer sets off, and the
                // pointer crosses into the next window about 60 ms into the entrance (341 ms)
                // and moves on through the rest of it. snip's log line `overlay animation
                // phase="entrance"` tells how its frames came.
                let a = (first.right - geo.px(40.0), row);
                let b = (a.0 + geo.px(320.0), row);
                let speed = f64::from(geo.px(400.0));
                place(a, 100);
                ctx.ready_to_trigger()?;
                self.begin(out, job(ctx, geo, None))?;
                let (moved, pressed) = std::thread::scope(|s| {
                    let mover = s.spawn(|| play(clock, a, &[Step::Move(b, speed)], sc.rate));
                    std::thread::sleep(Duration::from_millis(30));
                    let pressed = sys::press_win_shift_s(clock);
                    (mover.join(), pressed)
                });
                moved.map_err(|_| "the pointer's moves failed".to_owned())?;
                pressed.ok_or("the key press was refused")?;
                self.end(out, 900)?;
                if !visible(pid, OVERLAY) {
                    out.notes.push("the overlay was not seen open".to_owned());
                }
            }
            Kind::HoverBar => {
                open_overlay(ctx, pid, geo)?;
                let r = geo.bar.rect;
                let y = (r.top + r.bottom) / 2;
                let (a, b) = ((r.left - geo.px(40.0), y), (r.right + geo.px(40.0), y));
                place(a, 250);
                self.begin(out, job(ctx, geo, None))?;
                let played = play(clock, a, &[Step::Move(b, speed)], sc.rate);
                self.end(out, 300)?;
                note_input(clock, out, &played, false);
            }
            Kind::ModeMenu => {
                open_overlay(ctx, pid, geo)?;
                let c = geo
                    .control(ControlId::ModeMenu)
                    .ok_or("the bar has no mode button")?;
                place(c, 300);
                self.begin(out, job(ctx, geo, None))?;
                click(c);
                std::thread::sleep(Duration::from_millis(500));
                // A click outside the menu's items closes it.
                click(c);
                self.end(out, 400)?;
            }
            Kind::NewSmall
            | Kind::NewLarge
            | Kind::ExtractorDrag
            | Kind::RegionAfterStill
            | Kind::ExtractorAfterStill => {
                if matches!(sc.kind, Kind::ExtractorDrag | Kind::ExtractorAfterStill) {
                    // Win+Shift+T: the same rectangle drag on the Text extractor's overlay,
                    // whose release reads the area's text.
                    open_with(ctx, pid, geo, sys::press_win_shift_t)?;
                } else {
                    open_overlay(ctx, pid, geo)?;
                }
                let (w, h, x) = if sc.kind == Kind::NewSmall {
                    (300, 200, geo.p.width() as i32 / 2 - 150)
                } else {
                    (3000, 1800, m)
                };
                let (a, b, row) = geo.boxed(x, w, h, geo.px(16.0));
                note_box(out, a, b);
                if matches!(sc.kind, Kind::RegionAfterStill | Kind::ExtractorAfterStill) {
                    // At the drag's start, then nothing moves until the press.
                    place(a, STILL_BEFORE_MS);
                }
                let steps = [
                    Step::Down,
                    Step::Move(b, speed),
                    Step::Hold(HOLD_MS),
                    Step::Up,
                ];
                self.measured_drag(out, a, &steps, row, inside_spec(geo), 1)?;
            }
            Kind::ExtractorDuringCard => {
                open_with(ctx, pid, geo, sys::press_win_shift_t)?;
                // The probe row lies below the card, which slides in from 72 DIPs under its
                // place (9 to 60 DIPs under the bar), shadow included; the box's top edge
                // runs under it.
                let (a, b, row) = geo.boxed(m, 3000, 1800, geo.px(160.0));
                note_box(out, a, b);
                // A first drag over the pattern, which holds no text anywhere: once its glow
                // has shown its time, the "no text" card slides in under the bar.
                let scanned = ctx.log.mark();
                place(a, 60);
                let first = (a.0 + geo.px(300.0), a.1 + geo.px(200.0));
                play(
                    clock,
                    a,
                    &[
                        Step::Down,
                        Step::Move(first, SETUP_SPEED),
                        Step::Hold(60.0),
                        Step::Up,
                    ],
                    MOUSE_RATE,
                );
                let released = std::time::Instant::now();
                let line = ctx
                    .log
                    .wait_for_more(EXTRACTED, &scanned, Duration::from_secs(5))?;
                if !line.contains("words=false") {
                    out.notes
                        .push("the first drag's area held text: no card showed".to_owned());
                }
                // The measured drag presses as the card starts to slide in (placing the
                // pointer takes 120 ms), and runs on through its hold and its leave.
                let card = released + Duration::from_millis(GLOW_HELD_MS);
                std::thread::sleep(card.saturating_duration_since(std::time::Instant::now()));
                let steps = [
                    Step::Down,
                    Step::Move(b, speed),
                    Step::Hold(HOLD_MS),
                    Step::Up,
                ];
                self.measured_drag(out, a, &steps, row, inside_spec(geo), 1)?;
            }
            Kind::RegionSecondDrag => {
                open_overlay(ctx, pid, geo)?;
                let (a, b, row) = geo.boxed(m, 3000, 1800, geo.px(16.0));
                note_box(out, a, b);
                // A first, small selection right of the measured box, made quickly; the
                // measured drag then starts outside it, which starts a new selection.
                let w = geo.p.width() as i32;
                let first = (w - geo.px(260.0), geo.px(200.0));
                let first_end = (w - geo.px(80.0), geo.px(320.0));
                place(first, 60);
                play(
                    clock,
                    first,
                    &[
                        Step::Down,
                        Step::Move(first_end, SETUP_SPEED),
                        Step::Hold(60.0),
                        Step::Up,
                    ],
                    MOUSE_RATE,
                );
                place(a, 500);
                let steps = [
                    Step::Down,
                    Step::Move(b, speed),
                    Step::Hold(HOLD_MS),
                    Step::Up,
                ];
                self.measured_drag(out, a, &steps, row, inside_spec(geo), 1)?;
            }
            Kind::ResizeCorner | Kind::ResizeEdge => {
                open_overlay(ctx, pid, geo)?;
                let (a, b, row) = geo.boxed(m, 3000, 1800, geo.px(40.0));
                self.make_box(a, b);
                note_box(out, a, b);
                let dx = ((b.0 - a.0) / 3).min(800);
                let (from, to) = if sc.kind == Kind::ResizeCorner {
                    (b, (b.0 - dx, b.1 - dx * 3 / 5))
                } else {
                    let y = (a.1 + b.1) / 2;
                    ((b.0, y), (b.0 - dx, y))
                };
                let steps = [
                    Step::Down,
                    Step::Move(to, speed),
                    Step::Hold(HOLD_MS),
                    Step::Up,
                ];
                self.measured_drag(out, from, &steps, row, inside_spec(geo), -1)?;
            }
            Kind::MoveBody => {
                open_overlay(ctx, pid, geo)?;
                let w = 3000.min(geo.p.width() as i32 - 2 * m - geo.px(400.0));
                let (a, b, row) = geo.boxed(m, w, 1500, geo.px(40.0));
                self.make_box(a, b);
                note_box(out, a, b);
                let dx = 600.min(geo.p.right - m - b.0);
                if dx < 100 {
                    return Err(format!("no room to move the box ({dx} px)"));
                }
                let from = (a.0 + (b.0 - a.0) / 4, (a.1 + b.1) / 2);
                let steps = [
                    Step::Down,
                    Step::Move((from.0 + dx, from.1), speed),
                    Step::Hold(HOLD_MS),
                    Step::Up,
                ];
                self.measured_drag(out, from, &steps, row, inside_spec(geo), 1)?;
            }
            Kind::BlurDrag => {
                // A pixelated rectangle dragged out inside a large selection: on the
                // gradient pattern a Gaussian blur changes too little to find its edge,
                // blocks change every row but their middle ones.
                open_overlay(ctx, pid, geo)?;
                let (a, b, row) = geo.boxed(m, 3000, 1800, geo.px(40.0));
                self.make_box(a, b);
                note_box(out, a, b);
                let bounds = Rect {
                    left: a.0,
                    top: a.1,
                    right: b.0 + 1,
                    bottom: b.1 + 1,
                };
                let inset = geo.px(8.0);
                self.choose_pixelate(bounds, (a.0 + geo.px(80.0), b.1 - geo.px(80.0)))?;
                // The blocks' top two pixels above the probe row: off their middle row.
                let from = (a.0 + geo.px(60.0), row - 2);
                let to = (
                    b.0 - geo.px(60.0),
                    (from.1 + geo.px(300.0)).min(b.1 - inset),
                );
                if to.0 - from.0 < 400 {
                    return Err(format!("no room for the blur ({} px)", to.0 - from.0));
                }
                let steps = [
                    Step::Down,
                    Step::Move(to, speed),
                    Step::Hold(HOLD_MS),
                    Step::Up,
                ];
                self.measured_drag_within(
                    out,
                    from,
                    &steps,
                    (row, changed_spec(geo)),
                    1,
                    (a.0 + inset, b.0 - inset),
                    &as_is,
                )?;
            }
            Kind::PenStroke | Kind::PenScribble | Kind::LineDrag => {
                // A pen stroke, or a Line shape, drawn along the probe row inside a large
                // selection: on that row the ink runs from where it started to the pointer.
                // Markup drags are frame paced; ink takes every position.
                // The scribble wobbles a pixel either side of the row, which its ink still
                // covers.
                open_overlay(ctx, pid, geo)?;
                let (a, b, row) = geo.boxed(m, 3000, 1800, geo.px(40.0));
                self.make_box(a, b);
                note_box(out, a, b);
                let bounds = Rect {
                    left: a.0,
                    top: a.1,
                    right: b.0 + 1,
                    bottom: b.1 + 1,
                };
                let inset = geo.px(8.0);
                let line = sc.kind == Kind::LineDrag;
                self.choose_drawing_tool(bounds, (a.0 + geo.px(80.0), b.1 - geo.px(80.0)), line)?;
                let from = (a.0 + geo.px(60.0), row);
                let to = (b.0 - geo.px(60.0), row);
                if to.0 - from.0 < 400 {
                    return Err(format!("no room for the stroke ({} px)", to.0 - from.0));
                }
                let stroke = if sc.kind == Kind::PenScribble {
                    Step::Wobble(to, speed, 1)
                } else {
                    Step::Move(to, speed)
                };
                let steps = [Step::Down, stroke, Step::Hold(HOLD_MS), Step::Up];
                self.measured_drag_within(
                    out,
                    from,
                    &steps,
                    (row, changed_spec(geo)),
                    1,
                    (a.0 + inset, b.0 - inset),
                    &as_is,
                )?;
            }
            Kind::EscExit => {
                open_overlay(ctx, pid, geo)?;
                self.begin(out, job(ctx, geo, None))?;
                sys::press_key(ESC);
                self.end(out, 800)?;
                if visible(pid, OVERLAY) {
                    return Err("Esc did not close the overlay".to_owned());
                }
            }
            Kind::Confirm => {
                open_overlay(ctx, pid, geo)?;
                let (a, b, _) = geo.boxed(geo.p.width() as i32 / 2 - 200, 400, 300, 0);
                self.make_box(a, b);
                self.begin(out, job(ctx, geo, None))?;
                sys::press_enter();
                self.end(out, 1600)?;
                if visible(pid, OVERLAY) {
                    return Err("Enter did not confirm the capture".to_owned());
                }
                for (class, what) in [(CARD, "corner card"), (TOAST, "toast")] {
                    if !visible(pid, class) {
                        out.notes.push(format!("the {what} was not seen"));
                    }
                }
            }
            Kind::SecondCapture => {
                if !visible(pid, CARD) {
                    out.notes
                        .push("no card on screen: one capture made first".to_owned());
                    wait_idle(pid, false);
                    open_overlay(ctx, pid, geo)?;
                    let (a, b, _) = geo.boxed(geo.p.width() as i32 / 2 - 200, 400, 300, 0);
                    self.make_box(a, b);
                    sys::press_enter();
                    sys::wait_for(Duration::from_secs(2), || visible(pid, CARD));
                    std::thread::sleep(Duration::from_millis(500));
                }
                if !visible(pid, CARD) {
                    return Err("the corner card is not on screen".to_owned());
                }
                place(geo.park, 100);
                ctx.ready_to_trigger()?;
                self.begin(out, job(ctx, geo, None))?;
                sys::press_win_shift_s(clock).ok_or("the key press was refused")?;
                self.end(out, 900)?;
                if !visible(pid, OVERLAY) {
                    out.notes.push("the overlay was not seen open".to_owned());
                }
            }
            Kind::ZonesHover => {
                // The window sweep's path, in Rectangle mode with nothing pressed: each
                // window, and its parts, light up as the pointer crosses them.
                if geo.parts.len() < 2 {
                    return Err(format!(
                        "pattern.exe --windows shows {} extra windows",
                        geo.parts.len()
                    ));
                }
                open_overlay(ctx, pid, geo)?;
                let (first, last) = (geo.parts[0], geo.parts[geo.parts.len() - 1]);
                let y = (first.top + first.bottom) / 2;
                let a = (first.left - geo.px(60.0), y);
                let b = (last.right + geo.px(60.0), y);
                place(a, 300);
                self.begin(out, job(ctx, geo, None))?;
                let played = play(clock, a, &[Step::Move(b, speed)], sc.rate);
                self.end(out, 300)?;
                note_input(clock, out, &played, false);
                out.crossings =
                    zone_crossings(&geo.parts, geo.vb.left, geo.scale, a.0, &played.moves);
                out.zone_sweep =
                    Some((a.0, played.moves.iter().map(|&(t, x, _)| (t, x)).collect()));
            }
            Kind::ZonesSettle => {
                // From where the overlay opened (nothing lights before the first move) to
                // the middle of one of the pattern's windows at 1500 px/s, stopping there or
                // creeping its last 50 px at 125 px/s. The row through it is watched too: a
                // small part's light may cross no other.
                let part = *geo
                    .parts
                    .get(geo.parts.len() / 2)
                    .ok_or("pattern.exe --windows shows no extra window")?;
                open_overlay(ctx, pid, geo)?;
                let stop = ((part.left + part.right) / 2, (part.top + part.bottom) / 2);
                let creep = speed < SETTLE_FAST;
                let creep_px = if creep {
                    (SETTLE_SLOW * SETTLE_CREEP_MS / 1000.0).round() as i32
                } else {
                    0
                };
                let mut steps = vec![Step::Move((stop.0 - creep_px, stop.1), SETTLE_FAST)];
                if creep {
                    steps.push(Step::Move(stop, SETTLE_SLOW));
                }
                let mut watched = job(ctx, geo, None);
                watched
                    .strips
                    .push(Strip::row(0, stop.1 as u32, geo.p.width()));
                self.begin(out, watched)?;
                let played = play(clock, geo.park, &steps, sc.rate);
                self.end(out, 450)?;
                note_input(clock, out, &played, false);
                out.judge = Judge::Settle {
                    fast_end: played.segments[0].1.saturating_sub(1),
                    moves: played.moves,
                    creep,
                };
            }
            Kind::PickerMove => {
                // The picker's magnifier and value follow the pointer along a row.
                open_with(ctx, pid, geo, sys::press_win_shift_c)?;
                let y = geo.p.height() as i32 / 2;
                let a = (m, y);
                let b = (geo.p.right - m, y);
                place(a, 300);
                self.begin(out, job(ctx, geo, None))?;
                let played = play(clock, a, &[Step::Move(b, speed)], sc.rate);
                self.end(out, 300)?;
                note_input(clock, out, &played, true);
            }
            Kind::PinDrag | Kind::PinZoom => {
                let result = self.pin_moves(out, sc);
                let closed = close_pins(pid);
                result?;
                closed?;
            }
            Kind::EditorPen => {
                let (h, picture) = self.open_editor()?;
                let result = self.editor_stroke(out, picture, sc);
                // Undone, so closing asks nothing; then closed.
                sys::press_ctrl(u16::from(b'Z'));
                std::thread::sleep(Duration::from_millis(30));
                let closed = super::close_editor(pid, h);
                result?;
                closed?;
            }
            Kind::Freeform => {
                open_overlay(ctx, pid, geo)?;
                let row = geo.bright_row(geo.top_min() + geo.px(60.0));
                let x0 = m + geo.px(40.0);
                let x1 = (x0 + 1600).min(geo.p.right - m - geo.px(40.0));
                let y1 = (row + 600).min(geo.p.bottom - m);
                note_box(out, (x0, row), (x1, y1));
                let steps = [
                    Step::Down,
                    Step::Move((x1, row), speed),
                    Step::Hold(HOLD_MS),
                    Step::Move((x1, y1), speed),
                    Step::Move((x0, y1), speed),
                    Step::Move((x0, row + geo.px(12.0)), speed),
                    Step::Up,
                ];
                self.measured_drag(out, (x0, row), &steps, row, line_spec(geo), 1)?;
            }
            Kind::WindowSweep => {
                if geo.parts.len() < 2 {
                    return Err(format!(
                        "pattern.exe --windows shows {} extra windows",
                        geo.parts.len()
                    ));
                }
                open_overlay(ctx, pid, geo)?;
                let (first, last) = (geo.parts[0], geo.parts[geo.parts.len() - 1]);
                let top = geo.parts.iter().map(|r| r.top).max().unwrap_or(first.top);
                let bottom = geo
                    .parts
                    .iter()
                    .map(|r| r.bottom)
                    .min()
                    .unwrap_or(first.bottom);
                let inset = geo.px(12.0);
                let centre = (top + bottom) / 2;
                let row = (top + inset..bottom - inset)
                    .filter(|y| geo.is_bright(*y))
                    .min_by_key(|y| (y - centre).abs())
                    .ok_or("no bright row crosses the extra windows")?;
                let a = (first.left - geo.px(60.0), row);
                let b = (last.right + geo.px(60.0), row);
                place(a, 300);
                self.begin(out, job(ctx, geo, Some((row, inside_spec(geo)))))?;
                let played = play(clock, a, &[Step::Move(b, speed)], sc.rate);
                self.end(out, 300)?;
                let state = |x: i32| {
                    geo.parts
                        .iter()
                        .position(|r| x >= r.left && x < r.right)
                        .map_or(0, |k| k + 1)
                };
                let mut expected: Vec<(i64, usize)> = Vec::new();
                let initial = state(a.0);
                let mut last_state = initial;
                for &(t, x, _) in &played.moves {
                    let s = state(x);
                    if s != last_state {
                        expected.push((t, s));
                        last_state = s;
                    }
                }
                out.judge = Judge::Windows {
                    initial,
                    expected,
                    strip_x: 0,
                    strip_w: geo.p.width(),
                };
            }
        }
        Ok(())
    }
}

/// The rectangle of the Quick markup toolbar's `id` button for a selection of `bounds` on
/// `monitor`, as the overlay places it.
fn markup_button(monitor: &snip_geometry::Monitor, bounds: Rect, id: ControlId) -> Option<Rect> {
    let scale = monitor.scale_percent;
    let bar = snip_render::markup_toolbar(
        ToolbarKind::Overlay,
        scale,
        snip_draw::Tool::Select,
        &snip_draw::default_style(),
        false,
        false,
        // Text is on by default (these settings leave `[text]` out): Scan text shows.
        snip_render::TextTools::Off,
        snip_render::RecordAction::Hidden,
    );
    let at = snip_render::place_toolbar(
        bounds,
        bar.rect.size(),
        monitor.bounds,
        dip_to_px(snip_render::TOOLBAR_GAP_DIP, scale),
    );
    bar.translate(at.x, at.y)
        .controls
        .iter()
        .find(|c| c.id == id)
        .map(|c| c.rect)
}

fn note_box(out: &mut Outcome, a: (i32, i32), b: (i32, i32)) {
    out.notes.push(format!(
        "from {},{} to {},{} ({}x{} px)",
        a.0,
        a.1,
        b.0,
        b.1,
        b.0 - a.0,
        b.1 - a.1
    ));
}

// ---------- Analysis ----------

/// One scenario's numbers and verdict.
struct Row {
    name: String,
    frames: usize,
    gaps: Option<Stats>,
    pacing: Pacing,
    grid: Grid,
    bursts: usize,
    latency: Option<Stats>,
    /// What snip logged about the measured drag.
    drag: Option<DragLog>,
    /// How its overlays opened ([`an::activation_cell`]).
    activation: String,
    pass: bool,
    reasons: Vec<String>,
    details: Vec<String>,
}

/// A scenario's frames as the analysis reads them.
struct Series {
    /// Present times, ms from the scenario's start.
    times: Vec<f64>,
    /// Whether each frame changed the watched rows.
    changed: Vec<bool>,
    /// The presents each frame stood for.
    merged: Vec<u32>,
    /// The bursts of change.
    bursts: Vec<(f64, f64)>,
    /// Where the picture should change every refresh: the bursts, or the pointer's motion.
    windows: Vec<(f64, f64)>,
    /// When the pointer moved (edge scenarios; empty for the others): the input's pace.
    moves: Vec<f64>,
    /// The harness's `SendInput` calls over [`STALL_MS`]: start and return, ms.
    stalls: Vec<(f64, f64)>,
    /// When the pointer crossed a window's edge, ms (zones sweeps; empty for the others).
    crossings: Vec<f64>,
    quiet: f64,
}

/// Whether each recorded frame changed the picture from the frame before; the first is the
/// reference and does not.
fn changed_frames<'a>(hashes: impl Iterator<Item = &'a Vec<u64>>) -> Vec<bool> {
    let mut prev: Option<&Vec<u64>> = None;
    hashes
        .map(|h| {
            let changed = prev.is_some_and(|p| p != h);
            prev = Some(h);
            changed
        })
        .collect()
}

impl Series {
    fn new(o: &Outcome, clock: &Qpc, refresh: f64) -> Series {
        let ms = |q: i64| clock.ms(o.origin, q);
        let frames = &o.recording.frames;
        let times: Vec<f64> = frames.iter().map(|f| ms(f.qpc)).collect();
        // The recording's first frame is what the screen showed before: the reference, not
        // a change (counted as one, the time from it to the overlay's first frame was
        // judged as a late gap: that is how long the overlay took to open, which the
        // benchmark measures, not a stall while the picture changes).
        let changed = changed_frames(frames.iter().map(|f| &f.hashes));
        let quiet = (6.0 * refresh).max(50.0);
        let bursts = an::bursts(&times, &changed, quiet);
        let windows: Vec<(f64, f64)> = match &o.judge {
            Judge::Edge { .. } => o.motion.iter().map(|&(a, b)| (ms(a), ms(b))).collect(),
            _ => bursts.clone(),
        };
        Series {
            times,
            changed,
            merged: frames.iter().map(|f| f.accumulated).collect(),
            bursts,
            windows,
            moves: o.moves.iter().map(|&q| ms(q)).collect(),
            stalls: o.stalls.iter().map(|&(a, b)| (ms(a), ms(b))).collect(),
            crossings: trace_or_fallback_crossings(&o.trace, o.zone_sweep.as_ref(), &o.crossings)
                .into_iter()
                .map(ms)
                .collect(),
            quiet,
        }
    }

    fn pacing(&self, refresh: f64) -> Pacing {
        an::late_frames(
            &self.times,
            &self.merged,
            &self.windows,
            &self.moves,
            refresh,
        )
    }

    fn grid(&self, period: f64) -> Grid {
        an::refresh_grid(
            &self.times,
            &self.merged,
            &self.changed,
            &self.windows,
            &self.moves,
            period,
        )
    }
}

/// The refresh grid's period: the median of every counted gap of the run (the monitor's
/// real rate, as the stamps count it), unless that strays over 10 % from `refresh`.
fn grid_period(series: &[Series], refresh: f64) -> f64 {
    let gaps: Vec<f64> = series.iter().flat_map(|s| s.pacing(refresh).gaps).collect();
    match stats(&gaps) {
        Some(s) if (s.p50 / refresh - 1.0).abs() <= 0.1 => s.p50,
        _ => refresh,
    }
}

/// The most late or missed frames described per scenario.
const CONTEXT_LINES: usize = 12;

/// One line per frame that closes a late gap or comes after a missed refresh, with the
/// frames around it. A late frame that counts says too whether a `SendInput` call stalled
/// in its gap, and what snip's frame trace (`chains`) shows there: its presents and the
/// refresh each was shown at ([`an::trace_context`]), so the report alone tells snip's
/// lateness from the compositor's.
fn context_lines(
    s: &Series,
    pacing: &Pacing,
    grid: &Grid,
    edges: Option<&[Option<i32>]>,
    chains: &[Vec<TracedFrame>],
    refresh: f64,
) -> Vec<String> {
    let mut at: Vec<usize> = pacing
        .late_at
        .iter()
        .copied()
        .chain(grid.missed_at.iter().map(|m| m.0))
        .collect();
    at.sort_unstable();
    at.dedup();
    let mut out: Vec<String> = at
        .iter()
        .take(CONTEXT_LINES)
        .map(|&i| {
            let late = pacing.late_at.contains(&i);
            let missed = grid.missed_at.iter().find(|m| m.0 == i).map_or(0, |m| m.1);
            let what = if late { "late" } else { "missed" };
            let grid_says = if grid.jitter_only(i) {
                "stamp jitter, 0 missed (not counted)".to_owned()
            } else if grid.nothing_new(i) {
                "nothing new shown, 0 missed (not counted)".to_owned()
            } else {
                format!("{missed} missed")
            };
            let trace_says = if pacing.on_time_at.contains(&i) {
                "; recorder only, Facet's frames on time (not counted)".to_owned()
            } else if pacing.stalled_at.contains(&i) {
                "; in a stall of the PC (SendInput over 1 ms), Facet kept its pace (not counted)"
                    .to_owned()
            } else if pacing.stalled_untraced_at.contains(&i) {
                let (st, e) = an::stall_span(&s.stalls, (s.times[i - 1], s.times[i]), refresh)
                    .unwrap_or_default();
                format!(
                    "; in a SendInput stall ({:.1} ms from {st:.1}) (not counted: PC stall, no \
                     trace)",
                    e - st
                )
            } else if pacing.idle_at.contains(&i) {
                "; Facet submitted nothing until the pointer crossed a window or panel edge \
                 (not counted: nothing to show)"
                    .to_owned()
            } else {
                String::new()
            };
            let ctx = an::frame_context(&s.times, &s.merged, &s.changed, edges, i);
            let mut counted = String::new();
            if pacing.late_after_at.contains(&i) && i > 0 {
                let (a, b) = (s.times[i - 1], s.times[i]);
                if let Some(&(st, e)) = s
                    .stalls
                    .iter()
                    .find(|&&(st, e)| e >= a - refresh && st <= b)
                {
                    let _ = write!(
                        counted,
                        "; in a SendInput stall ({:.1} ms at {st:.1})",
                        e - st
                    );
                }
                if let Some(trace) = an::trace_context(chains, (a, b), refresh) {
                    let _ = write!(counted, "; Facet's presents {trace}");
                }
            }
            format!(
                "{what} at {:.1} ms: {ctx}; grid: {grid_says}{trace_says}{counted}",
                s.times[i]
            )
        })
        .collect();
    if at.len() > CONTEXT_LINES {
        out.push(format!(
            "... {} more late or missed frames",
            at.len() - CONTEXT_LINES
        ));
    }
    out
}

fn analyse(o: &Outcome, s: &Series, clock: &Qpc, refresh: f64, period: f64, geo: &Geo) -> Row {
    let ms = |q: i64| clock.ms(o.origin, q);
    let frames = &o.recording.frames;
    let times = &s.times;
    let (bursts, quiet) = (&s.bursts, s.quiet);
    let mut details = o.notes.clone();
    // Times in this report are ms from here: lets a reader line them up with the trace.
    details.push(format!("time 0 at QPC {} ticks", o.origin));
    let mut reasons = Vec::new();
    let mut latency_values: Option<Vec<f64>> = None;
    // In Window mode the picture changes only when the pointer crosses into another
    // window, so the gaps between highlight changes say nothing: those scenarios are
    // judged by latency, and by every change showing before the next, alone.
    let judge_frames = !matches!(o.judge, Judge::Windows { .. });

    let windows = &s.windows;
    let mut pacing = s.pacing(refresh);
    let grid = s.grid(period);
    // A late stamp with every refresh around it filled is the recorder's, not snip's.
    pacing.excuse_jitter(&grid);
    // So is one where snip's own trace shows each present shown on time, at the input's pace.
    let chains: Vec<Vec<TracedFrame>> = o.trace.iter().flat_map(|t| t.chains(ms)).collect();
    pacing.excuse_confirmed_on_time(times, windows, &s.moves, &chains, refresh);
    // And one in a stall of the PC itself (the harness's input stalled), snip on its pace.
    pacing.excuse_input_stall(times, windows, &s.moves, &s.stalls, &chains, refresh);
    // Where the trace covers nothing (pins, the editor): a late frame no longer than the
    // PC's stall it lies in plus a refresh.
    if !o.scenario.kind.traced() {
        pacing.excuse_untraced_stall(times, &s.stalls, refresh);
    }
    // And a quiet spell of the zones' highlight: landed, nothing due until the pointer
    // crossed a window or pattern panel edge (including layers-only compositor commits).
    let hover_frames: Vec<Vec<an::HoverFrame>> = if s.crossings.is_empty() {
        Vec::new()
    } else {
        o.trace.iter().flat_map(|t| t.hover_frames(ms)).collect()
    };
    pacing.excuse_nothing_due(times, &s.crossings, &hover_frames, refresh);
    // The edge each frame's probe row shows, where the scenario reads one.
    let edges: Option<Vec<Option<i32>>> = match &o.judge {
        Judge::Bursts | Judge::Settle { .. } => None,
        Judge::Edge { strip_x, .. } | Judge::Windows { strip_x, .. } => Some(
            frames
                .iter()
                .map(|f| longest(&f.runs).map(|r| (strip_x + r.1) as i32))
                .collect(),
        ),
    };

    match &o.judge {
        Judge::Bursts => {}
        Judge::Settle {
            moves,
            fast_end,
            creep,
        } => {
            let moves: Vec<(f64, i32, i32)> =
                moves.iter().map(|&(t, x, y)| (ms(t), x, y)).collect();
            let slow_px = ZONES_SLOW_DIP_S * f64::from(geo.scale) / 100.0;
            let fast = (
                moves.first().map_or(0.0, |m| m.0),
                moves.get(*fast_end).map_or(0.0, |m| m.0),
            );
            let settled = if *creep {
                slowed_at(&moves, ZONES_SLOW_SPAN_MS, slow_px).map(|t| {
                    details.push(format!(
                        "the pointer read slow {:.1} ms after its creep began",
                        t - fast.1
                    ));
                    (t, ZONES_DWELL_MS, "reading slow")
                })
            } else {
                moves.last().map(|m| (m.0, ZONES_REST_MS, "last move"))
            };
            let (lit_fast, light) = settle(times, &s.changed, fast);
            if lit_fast > 0 {
                reasons.push(format!(
                    "{lit_fast} frames changed while the pointer travelled at {SETTLE_FAST} px/s"
                ));
            }
            match (settled, light) {
                (None, _) => reasons.push("the pointer never read slow".to_owned()),
                (Some(_), None) => reasons.push("no zone lit after the pointer settled".to_owned()),
                (Some((at, dwell, what)), Some(lit)) => {
                    let delay = lit - at;
                    let (lo, hi) = settle_window(dwell, refresh);
                    details.push(format!(
                        "zone lit {delay:.1} ms after the pointer's {what}, {:+.1} ms over the \
                         {dwell:.0} ms dwell (expected {lo:.1} to {hi:.1})",
                        delay - dwell
                    ));
                    if !(lo..=hi).contains(&delay) {
                        reasons.push(format!(
                            "zone lit {delay:.1} ms after the pointer's {what} ({:+.1} ms over \
                             the dwell), not {lo:.1} to {hi:.1} ms",
                            delay - dwell
                        ));
                    }
                }
            }
        }
        Judge::Edge {
            injected,
            hold,
            direction,
            strip_x,
            beside,
        } => {
            // The edge as the probe row shows it, confirmed by the row below it.
            let tol = geo.px(BESIDE_TOL_DIP).max(2) as u32;
            let at = |r: (u32, u32)| (strip_x + r.1) as i32;
            let raw: Vec<(f64, Option<i32>)> = frames
                .iter()
                .zip(times)
                .map(|(f, &t)| (t, an::confirmed(&f.runs, &f.beside, tol).map(at)))
                .collect();
            if *beside {
                // From the first move to the end of the hold: what the latency reads.
                let from = injected.first().map_or(0.0, |m| ms(m.0));
                let to = hold.map_or(f64::INFINITY, |h| ms(h.1));
                let read = (from, to);
                details.extend(unconfirmed_line(frames, times, read, *strip_x, tol));
            }
            let known: Vec<(f64, i32)> =
                raw.iter().filter_map(|(t, p)| p.map(|p| (*t, p))).collect();
            let offset = hold.and_then(|(a, b, x)| an::calibrate(&known, (ms(a), ms(b)), x));
            match offset {
                None => {
                    reasons.push("no frame showed the edge at rest (no calibration)".to_owned())
                }
                Some(off) => {
                    if off.abs() > geo.px(12.0) {
                        details.push(format!("offset {off} px is large: the edge may be misread"));
                    } else {
                        details.push(format!("edge offset {off} px"));
                    }
                    let inj: Vec<(f64, i32)> = injected.iter().map(|&(t, x)| (ms(t), x)).collect();
                    let shown: Vec<(f64, Option<i32>)> =
                        raw.iter().map(|&(t, p)| (t, p.map(|p| p - off))).collect();
                    let l = an::latency(&inj, &shown, *direction);
                    if l.beyond > 0 {
                        details.push(format!(
                            "{} frames showed the edge beyond the pointer",
                            l.beyond
                        ));
                    }
                    let seen = known.len();
                    details.push(format!("{seen} of {} frames showed the edge", frames.len()));
                    let limit = 2.0 * refresh;
                    details.extend(slow_lines(&an::slow_stretches(&l, limit), &inj, limit));
                    latency_values = Some(l.values);
                }
            }
        }
        Judge::Windows {
            initial,
            expected,
            strip_x,
            strip_w,
        } => {
            let tol = geo.px(8.0);
            let mut targets = Vec::with_capacity(geo.parts.len() + 1);
            targets.push((*strip_x as i32, (*strip_x + *strip_w) as i32));
            targets.extend(geo.parts.iter().map(|w| (w.left, w.right)));
            let shown: Vec<(f64, Option<(i32, i32)>)> = frames
                .iter()
                .zip(times)
                .map(|(f, &t)| {
                    let span = longest(&f.runs)
                        .map(|r| ((*strip_x + r.0) as i32, (*strip_x + r.1) as i32));
                    (t, span)
                })
                .collect();
            let exp: Vec<(f64, usize)> = expected.iter().map(|&(t, s)| (ms(t), s)).collect();
            let Transitions {
                mut values,
                missed,
                shown: responses,
            } = an::transition_response_latency(&exp, &targets, &shown, *initial, tol);
            details.push(format!(
                "{} highlight changes, {missed} not shown before the next",
                exp.len()
            ));
            // A crossing over the mark whose first frame merged presents the recorder did
            // not fetch: judged from Facet's frame trace ([`an::crossing_shown_by_trace`]).
            let facet: Vec<an::FacetFrame> =
                o.trace.iter().flat_map(|t| t.facet_frames(ms)).collect();
            let limit = 2.0 * refresh;
            for (value, &(t, ft)) in values.iter_mut().zip(&responses) {
                if *value <= limit {
                    continue;
                }
                let Some(i) = times.iter().position(|&x| x == ft) else {
                    continue;
                };
                // Before the recording's first frame: the frames the recorder took when it
                // began (time 0).
                let prev = if i == 0 { 0.0 } else { times[i - 1] };
                let merged = frames[i].accumulated;
                let judged = an::crossing_shown_by_trace(t, (prev, ft, merged), &facet, refresh);
                match judged {
                    Some(at) => {
                        details.push(format!(
                            "crossing at {t:.1} ms: recorded {:.1} ms, its frame merged {merged} \
                             presents; Facet's frame trace shows the crossing's frame handed to \
                             the compositor before its next frame: judged {:.1} ms",
                            *value,
                            at - t
                        ));
                        *value = at - t;
                    }
                    None => {
                        details.push(format!(
                            "crossing at {t:.1} ms: {:.1} ms, its frame merged {merged} \
                             presents; Facet's frame trace does not place it earlier: counted \
                             as recorded",
                            *value
                        ));
                        details.push(crossing_evidence(t, (prev, ft), times, frames, &facet));
                    }
                }
            }
            if missed > 0 {
                reasons.push(format!(
                    "{missed} highlight changes not shown before the next"
                ));
            }
            latency_values = Some(values);
        }
    }

    if let Some(e) = &o.error {
        reasons.push(e.clone());
    }
    // `PinZoom` sends discrete wheel notches 80 ms apart (> 50 ms `quiet`) and a pin zooms
    // atomically in one compositor frame with no glide, so every notch can legitimately be a
    // 1-frame burst dropped by `an::bursts`. For `PinZoom`, only zero changed frames means
    // nothing changed on screen.
    let no_change = if o.scenario.kind == Kind::PinZoom {
        !s.changed.iter().any(|&c| c)
    } else {
        windows.is_empty()
    };
    if frames.is_empty() {
        reasons.push("no frame was recorded".to_owned());
    } else if no_change && judge_frames {
        reasons.push("nothing changed on screen while measured".to_owned());
    }
    if pacing.excused > 0 {
        details.push(format!(
            "{} late frames were stamp jitter alone or showed nothing new (no refresh \
             missed): not counted",
            pacing.excused
        ));
    }
    if pacing.on_time > 0 {
        details.push(format!(
            "{} late frames were the recorder's alone: Facet's frame trace shows each of its \
             presents across them shown on time, at the input's pace: not counted",
            pacing.on_time
        ));
    }
    if pacing.stalled > 0 {
        details.push(format!(
            "{} late frames fell in a stall of the PC (one of the harness's SendInput calls \
             took over 1 ms) while Facet's frame trace shows it presenting at its pace: not \
             counted",
            pacing.stalled
        ));
    }
    if pacing.stalled_untraced > 0 {
        details.push(format!(
            "{} late frames fell in a stall of the PC (SendInput calls over 1 ms), no longer \
             than the stall plus an interval, where Facet's frame trace does not reach: not \
             counted",
            pacing.stalled_untraced
        ));
    }
    if pacing.idle > 0 {
        details.push(format!(
            "{} late frames ended a spell in which Facet's frame trace shows nothing due, its \
             next present within {:.0} ms of the pointer crossing a window's edge: not counted",
            pacing.idle,
            an::CROSSING_NEAR_MS
        ));
    }
    if !o.trace.is_empty() {
        details.push(format!(
            "Facet's frame trace: {} in {} overlay sessions",
            trace_counts(&o.trace),
            o.trace.len()
        ));
    }
    if judge_frames && !pacing.passes() {
        reasons.push(format!(
            "{} late frames ({} in the first two)",
            pacing.late(),
            pacing.late_start
        ));
    }
    if let Some(max) = o.scenario.kind.max_bursts()
        && judge_frames
        && bursts.len() > max
    {
        reasons.push(format!(
            "the animation came in {} bursts (it stalled for more than {quiet:.0} ms)",
            bursts.len()
        ));
    }
    let latency = latency_values.as_deref().and_then(stats);
    match (&latency_values, latency) {
        (Some(_), None) => reasons.push("no frame to measure the latency on".to_owned()),
        (_, Some(l)) if l.p95 > 2.0 * refresh => reasons.push(format!(
            "latency p95 {:.1} ms is over 2 refresh intervals ({:.1} ms)",
            l.p95,
            2.0 * refresh
        )),
        _ => {}
    }
    if bursts.len() > 1 {
        let between: Vec<String> = bursts
            .windows(2)
            .map(|w| format!("{:.0}", w[1].0 - w[0].1))
            .collect();
        details.push(format!(
            "{} bursts of change, quiet {} ms between",
            bursts.len(),
            between.join(", ")
        ));
    }
    let merged = frames.iter().filter(|f| f.accumulated > 1).count();
    let busy = frames.iter().map(|f| f.busy_us).max().unwrap_or(0);
    details.push(format!(
        "recorder: {merged} frames merged presents ({} counted gaps split by them), longest \
         {:.1} ms over a frame, {} lost",
        pacing.split,
        f64::from(busy) / 1000.0,
        o.recording.lost
    ));
    if grid.slots > 0 {
        details.push(format!(
            "refresh grid: {} refreshes, {} missed, {} frames moved a slot for stamp jitter",
            grid.slots,
            grid.missed,
            grid.jitter_at.len()
        ));
    }
    if pacing.input_paced > 0 {
        details.push(format!(
            "{} counted gaps judged at the pointer's pace: it moved less often than once per \
             refresh around them",
            pacing.input_paced
        ));
    }
    details.extend(context_lines(
        s,
        &pacing,
        &grid,
        edges.as_deref(),
        &chains,
        refresh,
    ));
    if let Some(d) = &o.drag {
        details.push(drag_detail(d));
    }
    Row {
        name: o.scenario.name(),
        frames: frames.len(),
        gaps: stats(&pacing.gaps),
        pass: reasons.is_empty(),
        pacing,
        grid,
        bursts: bursts.len(),
        latency,
        drag: o.drag,
        activation: an::activation_cell(&o.opened),
        reasons,
        details,
    }
}

/// When the pointer moving through `moves` (ms, x, y) first reads slow by the lens's own
/// measure (snip-core's `loupe::Pace`): at a move with its path over the `span` ms before
/// it under `limit` px/s, the step across the span's start counted for its part inside.
/// Only once the moves have lasted `span`. `None` if it never does.
fn slowed_at(moves: &[(f64, i32, i32)], span: f64, limit: f64) -> Option<f64> {
    let t0 = moves.first()?.0;
    (1..moves.len())
        .map(|i| {
            let cutoff = moves[i].0 - span;
            let path: f64 = (1..=i)
                .rev()
                .map(|j| (moves[j - 1], moves[j]))
                .take_while(|(_, b)| b.0 > cutoff)
                .map(|(a, b)| {
                    let step = f64::from(b.1 - a.1).hypot(f64::from(b.2 - a.2));
                    let inside = if a.0 >= cutoff {
                        1.0
                    } else {
                        (b.0 - cutoff) / (b.0 - a.0)
                    };
                    step * inside
                })
                .sum();
            (moves[i].0, path * 1000.0 / span)
        })
        .find(|&(t, speed)| t - t0 >= span && speed < limit)
        .map(|(t, _)| t)
}

/// When the zone's light may show, ms after the pointer settled, for a lens `dwell` (ms)
/// at `refresh` (ms): from the dwell to two refreshes plus [`SETTLE_TOL_MS`] after it. The
/// timer fires at the deadline; the frame it paints then waits for a refresh, the
/// compositor and scan-out (at 240 Hz: 70 to 81.3 ms at rest, 60 to 71.3 ms slow).
fn settle_window(dwell: f64, refresh: f64) -> (f64, f64) {
    (dwell, dwell + 2.0 * refresh + SETTLE_TOL_MS)
}

/// The frames of a `zones settle` scenario (present times in ms, and whether each changed
/// the picture): how many changed while the pointer travelled fast (`fast`, ms), and when
/// the first change from the travel's start on came, the light.
fn settle(times: &[f64], changed: &[bool], fast: (f64, f64)) -> (usize, Option<f64>) {
    let changes = || {
        times
            .iter()
            .zip(changed)
            .filter(|(_, c)| **c)
            .map(|(t, _)| *t)
    };
    let lit_fast = changes().filter(|t| (fast.0..=fast.1).contains(t)).count();
    (lit_fast, changes().find(|t| *t >= fast.0))
}

/// What the report says about the frames from `from` to `to` (ms) whose probe row showed an
/// edge the row below it did not confirm (left out of the latency): how many, and the first
/// one's two edges, so
/// a run of them (something on screen, not the outline) can be told from the odd frame
/// whose probe row lay on the outline's bottom line. `None` when there are none.
fn unconfirmed_line(
    frames: &[snip_e2e::recorder::Frame],
    times: &[f64],
    (from, to): (f64, f64),
    strip_x: u32,
    tol: u32,
) -> Option<String> {
    let at =
        |r: Option<(u32, u32)>| r.map_or("none".to_owned(), |r| format!("{} px", strip_x + r.1));
    let mut left_out = frames
        .iter()
        .zip(times)
        .filter(|(_, t)| (from..=to).contains(*t))
        .filter(|(f, _)| {
            longest(&f.runs).is_some() && an::confirmed(&f.runs, &f.beside, tol).is_none()
        });
    let (first, t) = left_out.next()?;
    let below = first.beside.first().and_then(|b| longest(b));
    Some(format!(
        "{} frames' edge not confirmed {BESIDE_DIP} DIPs below the probe row (left out of the \
         latency); the first at {t:.1} ms: edge at {}, below it {}",
        left_out.count() + 1,
        at(longest(&first.runs)),
        at(below)
    ))
}

/// What a window-sweep crossing over the mark that Facet's trace did not place earlier was
/// judged from, for a reader to tell Facet's late frame from the recorder's: the recorded
/// frames from the one before it (`prev`, ms) to the one that showed it (`frame`), with the
/// presents each merged, and Facet's traced frames from 2 ms before the crossing to 2 ms
/// after that frame: start, handed over (`done`), `H` where it brought a new highlight,
/// and its window.
fn crossing_evidence(
    crossing: f64,
    (prev, frame): (f64, f64),
    times: &[f64],
    frames: &[snip_e2e::recorder::Frame],
    facet: &[an::FacetFrame],
) -> String {
    let recorded: Vec<String> = times
        .iter()
        .zip(frames)
        .filter(|(t, _)| (prev..=frame).contains(*t))
        .map(|(t, f)| format!("{t:.2} x{}", f.accumulated))
        .collect();
    let traced: Vec<String> = facet
        .iter()
        .filter(|f| f.done >= crossing - 2.0 && f.start <= frame + 2.0)
        .map(|f| {
            format!(
                "{:.2}-{:.2}{} w{}",
                f.start,
                f.done,
                if f.highlight { " H" } else { "" },
                f.window
            )
        })
        .collect();
    format!(
        "  recorded frames {prev:.2}..{frame:.2} (ms, presents merged): {}; Facet's frames \
         (start-handed over): {}",
        if recorded.is_empty() {
            "none".to_owned()
        } else {
            recorded.join(", ")
        },
        if traced.is_empty() {
            "none".to_owned()
        } else {
            traced.join(", ")
        }
    )
}

/// The most stretches of slow frames described per scenario.
const SLOW_LINES: usize = 3;

/// One line per stretch of frames whose latency is over `limit` (ms from the scenario's
/// start): where its worst frame's edge was, and the pointer (`injected`) then.
fn slow_lines(stretches: &[SlowStretch], injected: &[(f64, i32)], limit: f64) -> Vec<String> {
    let frames: usize = stretches.iter().map(|s| s.frames).sum();
    if frames == 0 {
        return Vec::new();
    }
    let n = stretches.len();
    let mut out = vec![format!(
        "latency over {limit:.1} ms: {frames} frames in {n} {}",
        if n == 1 { "stretch" } else { "stretches" }
    )];
    for s in stretches.iter().take(SLOW_LINES) {
        let (t, edge) = s.worst_at;
        let pointer = injected
            .iter()
            .rev()
            .find(|(ti, _)| *ti <= t)
            .map_or("-".to_owned(), |(_, x)| x.to_string());
        out.push(format!(
            "slow from {:.1} to {:.1} ms ({} frames): worst {:.1} ms at {t:.1} ms, edge at \
             {edge} px, pointer then at {pointer} px",
            s.from, s.to, s.frames, s.worst
        ));
    }
    if stretches.len() > SLOW_LINES {
        out.push(format!(
            "... {} more slow stretches",
            stretches.len() - SLOW_LINES
        ));
    }
    out
}

/// Fails `row` when one of the overlays its scenario opened did not open as `expected`
/// (`Focused`, or `Unfocused` with `--unfocused`), and notes when snip logged none.
fn judge_activation(row: &mut Row, o: &Outcome, expected: &str) {
    if let Some(problem) = an::activation_problem(&o.opened, expected) {
        row.reasons.push(problem);
        row.pass = false;
    } else if o.opened.is_empty() && o.error.is_none() {
        row.details
            .push("Facet logged no overlay shown: how it opened is unknown".to_owned());
    }
}

/// A scenario run without the recorder (`--no-recorder`): only snip's log says how its
/// drag went, shown and not judged; it fails only on an error, or when snip logged no drag.
fn analyse_log_only(o: &Outcome) -> Row {
    let mut details = o.notes.clone();
    let mut reasons: Vec<String> = o.error.iter().cloned().collect();
    match &o.drag {
        Some(d) => details.push(drag_detail(d)),
        None => reasons.push("Facet logged no drag while measured".to_owned()),
    }
    Row {
        name: o.scenario.name(),
        frames: 0,
        gaps: None,
        pacing: Pacing::default(),
        grid: Grid::default(),
        bursts: 0,
        latency: None,
        drag: o.drag,
        activation: an::activation_cell(&o.opened),
        pass: reasons.is_empty(),
        reasons,
        details,
    }
}

/// snip's own account of a drag, for the details.
fn drag_detail(d: &DragLog) -> String {
    let signal = d
        .worst_gap_signal_ms
        .map_or("unknown".to_owned(), |v| format!("{v:.1} ms"));
    let mut t = format!(
        "Facet: {} frames, longest gap {:.1} ms (signal to signal {signal})",
        d.frames, d.longest_gap_ms
    );
    match d.dxgi {
        Some(x) => {
            let _ = write!(
                t,
                "; DXGI frame statistics: {} refreshes, {} with a new frame, {} missed, worst \
                 gap {} refreshes ({} pauses left out, {} samples without statistics, {} resets)",
                x.refreshes, x.new_frames, x.missed, x.worst_gap, x.pauses, x.unavailable, x.resets
            );
        }
        None => t.push_str("; no DXGI frame statistics in its log"),
    }
    t
}

/// The table's DXGI cell: refreshes missed of those counted, and the worst gap.
fn dxgi_cell(d: Option<&DragLog>) -> String {
    match d.and_then(|d| d.dxgi) {
        Some(x) => format!("{} of {} ({})", x.missed, x.refreshes, x.worst_gap),
        None => "-".to_owned(),
    }
}

/// The table's cell for snip's worst gap between two frame signals.
fn signal_cell(d: Option<&DragLog>) -> String {
    d.and_then(|d| d.worst_gap_signal_ms)
        .map_or("-".to_owned(), |v| format!("{v:.1}"))
}

// ---------- The run ----------

/// `harness smooth`.
pub(crate) fn smooth(args: &Args) -> Result<bool, String> {
    if let Some((exe, pid)) = sys::find_core() {
        return Err(format!(
            "a {exe} runs (process {pid}): quit it first; this run never touches it"
        ));
    }
    let scenarios = chosen(&args.only, args.no_recorder);
    if scenarios.is_empty() {
        let names: Vec<String> = all_scenarios().iter().map(Scenario::name).collect();
        return Err(format!(
            "--only matches no scenario; they are: {}",
            names.join(", ")
        ));
    }
    let started = std::time::Instant::now();
    let ctx = Ctx::new(args)?;
    let snip = ctx.start_snip(args)?;
    let backup = sys::backup_clipboard();
    let result = run_all(args, &scenarios, ctx, snip);
    let clipboard = match &backup {
        Some(b) if sys::restore_clipboard(b) => {
            if b.skipped > 0 {
                format!(
                    "clipboard put back ({} formats held as handles could not be kept)",
                    b.skipped
                )
            } else {
                "clipboard put back as it was".to_owned()
            }
        }
        Some(_) => {
            sys::empty_clipboard();
            "the clipboard could not be put back: emptied".to_owned()
        }
        None => {
            sys::empty_clipboard();
            "the clipboard could not be read at the start: emptied".to_owned()
        }
    };
    // SNIP_E2E_KEEP=1 keeps the folder (snip's log, its frame trace) to be read, as for the
    // end-to-end cases; whoever sets it deletes the folder afterwards.
    super::remove_scratch(&args.dir);
    let (mut text, passed) = match result {
        Ok(r) => r,
        Err(e) => {
            eprintln!("harness: {clipboard}");
            return Err(e);
        }
    };
    let _ = writeln!(
        text,
        "\n{clipboard}; took {:.0} s.",
        started.elapsed().as_secs_f64()
    );
    print!("{text}");
    let out = args.out.clone().unwrap_or_else(|| {
        let stamp: String = sys::utc_now_iso().chars().filter(|c| *c != ':').collect();
        snip_e2e::results_dir().join(format!("smooth-{stamp}.md"))
    });
    write_report(&out, &text)?;
    println!("written to {}", out.display());
    Ok(passed)
}

pub(super) fn write_report(out: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    std::fs::write(out, text).map_err(|e| format!("write {}: {e}", out.display()))
}

fn run_all(
    args: &Args,
    scenarios: &[Scenario],
    ctx: Ctx,
    snip: super::Proc,
) -> Result<(String, bool), String> {
    let header = sys::header();
    let (class, pm, sm) = sys::own_priority();
    if snip_e2e::is_provisional(class, pm, sm) {
        eprintln!(
            "harness: not at Normal priority on every core; the results are marked \
             provisional. Run `cargo xtask smooth` from your own terminal for numbers that count."
        );
    }
    let setup = |k: Kind| (k.mode(), k.zones_light());
    let mut current = setup(scenarios[0].kind);
    write_settings(&ctx, current.0, current.1)?;
    let pattern = ctx.start_pattern(&["--windows"])?;
    // snip's own trace of each drag frame, for the cross-check of late frames. The folder
    // is new for each run (`Ctx::new`), so the file holds this run's sessions alone.
    let trace_file = args.dir.join("frame-trace.csv");
    let pid = snip.pid();
    let geo = Geo::new(&ctx)?;
    let rec = if args.no_recorder {
        None
    } else {
        let rec = Recorder::start()?;
        if rec.size != (geo.p.width(), geo.p.height()) {
            return Err(format!(
                "Desktop Duplication sees {:?}, the primary monitor is {}x{}",
                rec.size,
                geo.p.width(),
                geo.p.height()
            ));
        }
        Some(rec)
    };
    let dwm_refresh = sys::refresh_ms(&ctx.clock);
    let run = Run {
        ctx: &ctx,
        pid,
        geo: &geo,
        rec: rec.as_ref(),
    };

    let mut outcomes = Vec::new();
    let mut fatal = None;
    for &sc in scenarios {
        if setup(sc.kind) != current {
            current = setup(sc.kind);
            wait_idle(pid, false);
            write_settings(&ctx, current.0, current.1)?;
        }
        if sc.kind != Kind::SecondCapture {
            wait_idle(pid, false);
        }
        let mut out = Outcome::new(sc);
        out.span.0 = ctx.clock.now();
        eprintln!("harness: {}", sc.name());
        if let Err(e) = run.scenario(sc, &mut out) {
            out.error = Some(e);
            ctx.check_after_failure();
        }
        if ctx.halt.is_set() {
            // Another Facet runs: no key, Esc included, may follow.
            fatal = Some(ctx.halt.why());
            outcomes.push(out);
            break;
        }
        match close_overlay(pid, &geo) {
            Ok(Some(how)) => out.notes.push(format!("closed with {how}")),
            Ok(None) => {}
            Err(e) => fatal = Some(e),
        }
        out.wall.1 = sys::wall_clock();
        out.span.1 = ctx.clock.now();
        // Ctx::pattern_shown's error: nothing more may be captured.
        let gone = |e: &str| e.starts_with("the pattern window is gone");
        let stop = fatal.is_some() || out.error.as_deref().is_some_and(gone);
        outcomes.push(out);
        if stop {
            break;
        }
    }
    drop(rec);
    ctx.stop_snip(snip);
    drop(pattern);
    if let Some(e) = fatal {
        return Err(e);
    }
    attach_logs(&ctx.data.join("logs"), &mut outcomes);
    let traced = attach_trace(&trace_file, &ctx.clock, &mut outcomes);

    // The refresh interval: the compositor's, or the frames' own cadence.
    let cadence = {
        let gaps: Vec<f64> = outcomes
            .iter()
            .flat_map(|o| {
                let t: Vec<f64> = o
                    .recording
                    .frames
                    .iter()
                    .map(|f| ctx.clock.ms(o.origin, f.qpc))
                    .collect();
                t.windows(2).map(|w| w[1] - w[0]).collect::<Vec<f64>>()
            })
            .filter(|g| *g > 0.5)
            .collect();
        stats(&gaps).map(|s| s.p50)
    };
    let refresh = dwm_refresh.or(cadence).unwrap_or(1000.0 / 60.0);
    let series: Vec<Series> = outcomes
        .iter()
        .map(|o| Series::new(o, &ctx.clock, refresh))
        .collect();
    let period = grid_period(&series, refresh);
    let rows: Vec<Row> = outcomes
        .iter()
        .zip(&series)
        .map(|(o, s)| {
            let mut row = if args.no_recorder {
                analyse_log_only(o)
            } else {
                analyse(o, s, &ctx.clock, refresh, period, &geo)
            };
            judge_activation(&mut row, o, ctx.activation());
            row
        })
        .collect();
    let passed = rows.iter().all(|r| r.pass);
    let text = report(
        &header,
        &ctx,
        &geo,
        (refresh, period),
        dwm_refresh,
        cadence,
        &rows,
        &outcomes,
        scenarios.len(),
        !args.no_recorder,
        &traced,
    );
    Ok((text, passed))
}

/// Gives each outcome the sessions of snip's frame trace (`file`) with a traced frame
/// during it, and says in a line what was read. A session on another clock than `clock` (its
/// `qpc_freq` differs) is left out: its times could not be compared with the recording's.
fn attach_trace(file: &Path, clock: &Qpc, outcomes: &mut [Outcome]) -> String {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let all = an::frame_trace(&text);
    let freq = clock.ticks(1000.0);
    let (sessions, other_clock): (Vec<TraceSession>, Vec<TraceSession>) =
        all.into_iter().partition(|s| s.qpc_freq == freq);
    for o in outcomes.iter_mut() {
        let (from, to) = o.span;
        o.trace = sessions
            .iter()
            .filter(|s| {
                s.rows
                    .iter()
                    .any(|r| r.paint_start_qpc >= from && r.paint_start_qpc <= to)
            })
            .cloned()
            .collect();
    }
    let mut line = format!(
        "Facet's frame trace (`SNIP_FRAME_TRACE`): {} in {} overlay sessions",
        trace_counts(&sessions),
        sessions.len()
    );
    if text.is_empty() {
        line.push_str(" (no trace written: a Facet build without it, or no press)");
    }
    if !other_clock.is_empty() {
        let _ = write!(
            line,
            "; {} sessions on another clock left out",
            other_clock.len()
        );
    }
    line
}

/// The frames of `sessions`, all and by kind: "120 frames (select 100, markup 20, other 0,
/// free 0)".
fn trace_counts(sessions: &[TraceSession]) -> String {
    let rows = || sessions.iter().flat_map(|s| &s.rows);
    let of = |k: TraceKind| rows().filter(|r| r.kind == k).count();
    format!(
        "{} frames (select {}, markup {}, other {}, free {}; {} of the layers alone)",
        rows().count(),
        of(TraceKind::Select),
        of(TraceKind::Markup),
        of(TraceKind::Other),
        of(TraceKind::Free),
        rows().filter(|r| r.layers_only).count()
    )
}

/// Gives each outcome the lines of snip's log written during it that report frames, or
/// warn, what the last drag logged after its measurement began says, and how the overlays
/// shown during it opened.
fn attach_logs(dir: &Path, outcomes: &mut [Outcome]) {
    let mut lines: Vec<(f64, String)> = Vec::new();
    // Read from the whole line: the copies kept are cut short.
    let mut drags: Vec<(f64, DragLog)> = Vec::new();
    let mut shown: Vec<(f64, OverlayShown)> = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !sys::is_core_log(&name) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        for l in text.lines() {
            if let (Some(s), Some(t)) = (an::overlay_shown(l), an::log_time(l)) {
                shown.push((t, s));
            }
            let wanted = l.contains("frames=") || l.contains(" WARN ") || l.contains(" ERROR ");
            if let (true, Some(t)) = (wanted, an::log_time(l)) {
                // A drag's line whole, and a fade's: their worst gap's parts are at the end.
                let keep = if l.contains("overlay drag ") || l.contains("overlay animation ") {
                    4000
                } else {
                    300
                };
                lines.push((t, l.chars().take(keep).collect()));
                if let Some(d) = an::drag_log(l) {
                    drags.push((t, d));
                }
            }
        }
    }
    lines.sort_by(|a, b| a.0.total_cmp(&b.0));
    shown.sort_by(|a, b| a.0.total_cmp(&b.0));
    for o in outcomes.iter_mut() {
        // Within the scenario only: the next one's overlay may open soon after it ends.
        o.opened = shown
            .iter()
            .filter(|(t, _)| *t >= o.wall.0 && *t <= o.wall.1)
            .map(|(_, s)| s.clone())
            .collect();
        o.logs = lines
            .iter()
            .filter(|(t, _)| *t >= o.wall.0 && *t <= o.wall.1 + 0.5)
            .map(|(_, l)| l.clone())
            .collect();
        o.drag = o.measured.and_then(|from| {
            drags
                .iter()
                .filter(|(t, _)| *t >= from && *t <= o.wall.1 + 0.5)
                .map(|(_, d)| *d)
                .next_back()
        });
    }
}

fn fmt_stats(s: Option<Stats>) -> String {
    s.map_or("-".to_owned(), |s| {
        format!("{:.1} / {:.1} / {:.1}", s.p50, s.p95, s.max)
    })
}

#[allow(clippy::too_many_arguments, reason = "one report from the run's parts")]
fn report(
    header: &str,
    ctx: &Ctx,
    geo: &Geo,
    (refresh, period): (f64, f64),
    dwm: Option<f64>,
    cadence: Option<f64>,
    rows: &[Row],
    outcomes: &[Outcome],
    planned: usize,
    recorder: bool,
    traced: &str,
) -> String {
    let mut t = String::new();
    let _ = writeln!(t, "# Facet smoothness, {}\n", sys::utc_now_iso());
    let _ = writeln!(t, "`{header}`\n");
    let opt = |v: Option<f64>| v.map_or("n/a".to_owned(), |v| format!("{v:.2} ms"));
    let _ = writeln!(
        t,
        "- Primary monitor {}x{} at {} %, {} monitor(s); refresh interval {:.2} ms \
         (compositor {}, frame cadence {})",
        geo.p.width(),
        geo.p.height(),
        geo.scale,
        ctx.layout.monitors().len(),
        refresh,
        opt(dwm),
        opt(cadence)
    );
    let _ = writeln!(t, "- {}", activation_note(ctx.unfocused));
    if !recorder {
        return report_log_only(t, rows, outcomes, planned);
    }
    // The refreshes an office mouse's moves lie apart, as `input_refreshes` counts them.
    let office_k = ((1000.0 / OFFICE_RATE / refresh).ceil() as u32).max(1);
    let _ = writeln!(
        t,
        "- Pass mark: no late frame, at most 1 in the first two; latency p95 at most 2 \
         intervals ({:.2} ms). A late frame after the first two counts only when Facet's own \
         frames do not vouch against it: one the refresh grid shows as stamp jitter alone \
         (every refresh around it filled) or closed by a frame that changed nothing is \
         listed but not counted, and so is one where \
         Facet's frame trace shows, from one interval before the gap to one after it, each of \
         Facet's presents shown exactly as many refreshes after the one before as their \
         present times lie apart (rounded, at least 1), none further apart than the input \
         allows (k below), on every swap chain with a traced frame within 8 intervals of it \
         (recorder only, Facet's frames on time); so is one in a stall of the PC itself (one \
         of the harness's SendInput calls took over 1 ms from an interval before the gap to \
         its end) where the trace shows Facet's presents across it no further apart than the \
         input allows plus half an interval, or, in the pin and editor scenarios the trace \
         does not cover, where the gap is no longer than the stall (first call's start to \
         last call's return) plus an interval (PC stall, no trace); so is one in the zones \
         sweeps where the trace shows no hover present or layer commit between the last one \
         before the gap and the highlight change ending it, that change within 2 ms of the \
         pointer crossing a window or pattern panel edge \
         (nothing to show: the highlight had landed). The trace covers every frame the overlay \
         presents (drags of the selection, markup strokes, presses on controls, and with \
         no button held: hover blends, the colour picker's moves, the highlight), not a \
         pin's moves, which the compositor makes; where it has no frame near a gap, or its statistics there are not to be \
         trusted (a refresh count that jumped, a present not traced or not known shown, its \
         refresh interval over 10 % off), the late frame counts. Window \
         sweeps: latency only, every highlight change shown before the next; a change whose \
         latency is over 2 intervals and whose first recorded frame merged N presents (at \
         every interval of the span from the frame before it, rounded) counts as shown at \
         the first of those presents, spread evenly over the span, that comes at or after \
         the start of Facet's first traced frame begun at least {:.1} ms after the one that \
         brought the new highlight was handed to the compositor (its commit or present \
         returned): the compositor's frame that one went out on took it (recorder merged, \
         Facet on time; a frame handed over closer to Facet's very next one may have missed \
         that compositor frame); where the span is longer \
         than its presents (the screen stood still before, as before a sweep's first \
         crossing, the span then from the recording's start) and Facet handed over no frame \
         in it before the crossing's, at the latest the first of the N presents can have \
         come, N - 1 times 0.9 intervals before the recorded frame, if not before that next \
         frame. Never earlier than Facet's own frame, so a frame Facet handed over late \
         stays late; otherwise the recorded time counts. A frame is late \
         when the gap before it, while the picture changes, is longer \
         than the input allows plus half an interval: 1.5 intervals ({:.2} ms) wherever the \
         pointer moves at least once per refresh (1000 and 8000 moves per s) and for \
         animations, as always; where it moves less often, k + 0.5 intervals, k the longest \
         wait between two consecutive moves around the gap (from 3 intervals before it to its \
         end; each move timed when its SendInput call returned) in intervals, rounded up: at \
         {OFFICE_RATE} moves per s k = {office_k}, \
         {:.2} ms. A refresh the input left without a new move is no late frame. A gap closed \
         by a recorded frame that merged N presents (Windows showed N frames, the recorder \
         fetched one) counts as N gaps of a Nth each.",
        2.0 * refresh,
        an::CROSSING_HANDED_MARGIN_MS,
        1.5 * refresh,
        (f64::from(office_k) + 0.5) * refresh
    );
    let _ = writeln!(
        t,
        "- Missed (shown, not judged): refreshes no frame filled, on a grid of {period:.3} ms \
         (the median counted gap) whose phase follows the last frames. Each frame takes the \
         nearest slot, a frame that merged N presents N slots; two stamps in one slot are \
         jitter, not a miss. An empty slot counts only if the frame after it changed the \
         picture, and of a gap the input made k intervals long (as for late frames) only the \
         empty slots beyond its k - 1: a missed refresh had a newer move to show. Each late or \
         missed frame is listed under its scenario: the gaps before, closed by and after it \
         (ms), the presents merged into and the change of the frames closing them, and where \
         the scenario reads one, the edge of the frames around it."
    );
    let _ = writeln!(
        t,
        "- Speeds: slow {SLOW} px/s, fast {FAST} px/s, {MOUSE_RATE} moves per s (`8k`: \
         {GAMING_RATE}, `125`: {OFFICE_RATE}). Latency: present time of a frame minus the time \
         the pointer first reached the edge it shows. A rectangle's edge is read on the probe \
         row and again {BESIDE_DIP} DIPs below it: a frame whose two rows disagree by more \
         than {BESIDE_TOL_DIP} DIPs (the probe row on the outline's bottom line, as on the \
         Text extractor's dashed line just outside the edge) is left out of the latency and \
         counted under its scenario."
    );
    let _ = writeln!(t, "{DXGI_NOTE}");
    let _ = writeln!(t, "- {traced}.");
    if outcomes.len() < planned {
        let _ = writeln!(
            t,
            "- **Stopped early**: {} of {planned} scenarios ran.",
            outcomes.len()
        );
    }
    let passed = rows.iter().filter(|r| r.pass).count();
    let _ = writeln!(t, "- Result: {passed} of {} scenarios pass.\n", rows.len());
    let _ = writeln!(
        t,
        "| scenario | opened | frames | gap ms p50 / p95 / max | late (first 2) | missed | \
         bursts | latency ms p50 / p95 / max (n) | DXGI missed of refreshes (worst) | \
         signal gap ms | result |"
    );
    let _ = writeln!(t, "|---|---|---|---|---|---|---|---|---|---|---|");
    for r in rows {
        let latency = match r.latency {
            Some(l) => format!("{} ({})", fmt_stats(Some(l)), l.n),
            None => "-".to_owned(),
        };
        let _ = writeln!(
            t,
            "| {} | {} | {} | {} | {} ({}) | {} | {} | {} | {} | {} | {} |",
            r.name,
            r.activation,
            r.frames,
            fmt_stats(r.gaps),
            r.pacing.late(),
            r.pacing.late_start,
            r.grid.missed,
            r.bursts,
            latency,
            dxgi_cell(r.drag.as_ref()),
            signal_cell(r.drag.as_ref()),
            if r.pass { "pass" } else { "FAIL" }
        );
    }
    details(&mut t, rows, outcomes);
    t
}

/// The report's line on how the overlays open: focused unless `unfocused`.
fn activation_note(unfocused: bool) -> &'static str {
    if unfocused {
        "Overlays open **without the focus** (`--unfocused`): the pattern's main window, over \
         every monitor, holds the foreground, so Facet opens each as over a full-screen program. \
         Opened: how each scenario's overlays opened (Facet's log); a scenario fails if one \
         opened focused."
    } else {
        "Overlays open focused, as in real use: the pattern's small focus window holds the \
         foreground, so Facet does not take the pattern for a full-screen program. Opened: how \
         each scenario's overlays opened (Facet's log); a scenario fails if one opened without \
         the focus."
    }
}

/// What the report says about snip's own numbers.
const DXGI_NOTE: &str = "- DXGI (shown, not judged until seen beside an on-screen run): \
    Facet's own count of the measured drag's refreshes, from its swap chains' frame \
    statistics after each frame (`IDXGISwapChain::GetFrameStatistics`, every monitor added \
    up): refreshes that showed no new frame, of those counted, and in brackets the most \
    refreshes one frame stayed on screen (1: none missed). Stretches of more than 8 \
    refreshes without a new frame (the pointer held still) are left out. Signal gap: Facet's \
    longest gap between two frames, measured between their frame signals \
    (`worst_gap_signal_ms`).";

/// The report of a run without the recorder: snip's own numbers per drag scenario.
fn report_log_only(mut t: String, rows: &[Row], outcomes: &[Outcome], planned: usize) -> String {
    let _ = writeln!(
        t,
        "- **Recorder off** (`--no-recorder`): the drag scenarios only, with no Desktop \
         Duplication recorder running, so nothing judges frames or latency; a scenario fails \
         only on an error, or when Facet logged no drag. Compare with a run with the \
         recorder on: what changes is the recorder's load, what stays is Facet's or the \
         compositor's."
    );
    let _ = writeln!(t, "{DXGI_NOTE}");
    if outcomes.len() < planned {
        let _ = writeln!(
            t,
            "- **Stopped early**: {} of {planned} scenarios ran.",
            outcomes.len()
        );
    }
    let passed = rows.iter().filter(|r| r.pass).count();
    let _ = writeln!(t, "- Result: {passed} of {} scenarios ran.\n", rows.len());
    let _ = writeln!(
        t,
        "| scenario | opened | Facet frames | longest gap ms | signal gap ms | DXGI missed of \
         refreshes (worst) | result |"
    );
    let _ = writeln!(t, "|---|---|---|---|---|---|---|");
    for r in rows {
        let (frames, longest) = r
            .drag
            .as_ref()
            .map_or(("-".to_owned(), "-".to_owned()), |d| {
                (d.frames.to_string(), format!("{:.1}", d.longest_gap_ms))
            });
        let _ = writeln!(
            t,
            "| {} | {} | {frames} | {longest} | {} | {} | {} |",
            r.name,
            r.activation,
            signal_cell(r.drag.as_ref()),
            dxgi_cell(r.drag.as_ref()),
            if r.pass { "shown" } else { "FAIL" }
        );
    }
    details(&mut t, rows, outcomes);
    t
}

/// Each scenario's reasons, details and snip's log lines.
fn details(t: &mut String, rows: &[Row], outcomes: &[Outcome]) {
    let _ = writeln!(t, "\n## Details\n");
    for (r, o) in rows.iter().zip(outcomes) {
        let _ = writeln!(t, "### {}\n", r.name);
        for reason in &r.reasons {
            let _ = writeln!(t, "- **{reason}**");
        }
        for d in &r.details {
            let _ = writeln!(t, "- {d}");
        }
        if !o.logs.is_empty() {
            let _ = writeln!(t, "- Facet's log:\n\n```text");
            for l in o.logs.iter().take(12) {
                let _ = writeln!(t, "{l}");
            }
            if o.logs.len() > 12 {
                let _ = writeln!(t, "... {} more", o.logs.len() - 12);
            }
            let _ = writeln!(t, "```");
        }
        let _ = writeln!(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The smooth run's editor (2026-12-11): a 2401 x 1401 capture from 60,406 shown at
    /// 100 % from 719,403. Along the whole 500 px/s stroke the ink's tip (the default pen,
    /// 4 px wide, its round end half covering the third pixel past the pointer's) reads at
    /// the offset the hold at its end calibrates; read by the ink's colour it read a pixel
    /// short on 97 % of the stroke.
    #[test]
    fn the_editor_pen_tip_reads_at_one_offset_along_the_stroke() {
        let pic = EditorPicture {
            shown: Rect {
                left: 719,
                top: 403,
                right: 719 + 2401,
                bottom: 403 + 1401,
            },
            from: (60, 406),
            size: (2401, 1401),
        };
        let row = pic.probe_row(0);
        let (sx, sy) = pic.shows(800, row);
        assert_eq!((sx, sy & 255), (800 - 719 + 60, 197));
        assert!((403 + 700..403 + 700 + 256).contains(&row));
        let (x0, x1) = (719 + 12, 719 + 2401 - 12);
        let expected: Vec<[u8; 4]> = (x0..x1)
            .map(|x| {
                let (px, py) = pic.shows(x, row);
                snip_e2e::pattern_pixel(px as u32, py as u32)
            })
            .collect();
        let spec = EdgeSpec {
            mark: Mark::Changed,
            channel: 1,
            merge_gap: 4,
            min_len: 9,
        };
        let ink = [0x24u8, 0x12, 0xE8, 0xFF];
        let tip_at = |pointer: i32| {
            let mut actual = expected.clone();
            for x in (pointer - 200).max(x0)..(pointer + 3).min(x1) {
                let cover = if x == pointer + 2 { 0.48 } else { 1.0 };
                let i = (x - x0) as usize;
                for c in 0..3 {
                    let (a, b) = (f32::from(ink[c]), f32::from(actual[i][c]));
                    actual[i][c] = (cover * a + (1.0 - cover) * b).round() as u8;
                }
            }
            let run = longest(&an::strip_runs(&actual, &expected, &spec)).unwrap();
            x0 + run.1 as i32 - pointer
        };
        let at_rest = tip_at(3030);
        assert_eq!(at_rest, 3);
        for pointer in (809..3030).step_by(7) {
            assert_eq!(tip_at(pointer), at_rest, "pointer at {pointer}");
        }
    }

    #[test]
    fn scenario_names_are_unique_and_filterable() {
        let all = all_scenarios();
        let names: Vec<String> = all.iter().map(Scenario::name).collect();
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "{names:?}");
        assert_eq!(all.len(), 53);
        // The entrance with a moving pointer: Window mode, an office mouse's rate.
        let moving = chosen(&["entrance-moving".to_owned()], false);
        assert_eq!(moving.len(), 1);
        assert_eq!(moving[0].kind.mode(), Mode::Window);
        assert_eq!(moving[0].rate, OFFICE_RATE);
        let newer = chosen(
            &[
                "zones".to_owned(),
                "picker".to_owned(),
                "pin-".to_owned(),
                "editor".to_owned(),
            ],
            false,
        );
        let names: Vec<String> = newer.iter().map(Scenario::name).collect();
        assert_eq!(
            names,
            [
                "zones hover slow",
                "zones hover fast",
                "zones settle fast 125",
                "zones settle slow 125",
                "picker move slow",
                "picker move fast",
                "pin drag slow",
                "pin drag fast",
                "pin zoom",
                "editor pen slow",
                "editor pen fast"
            ]
        );
        // None of them is a drag of the overlay's: `--no-recorder` leaves them out.
        assert!(newer.iter().all(|s| !s.kind.drags()));
        let blur = chosen(&["blur".to_owned()], false);
        let names: Vec<String> = blur.iter().map(Scenario::name).collect();
        assert_eq!(names, ["blur drag large slow", "blur drag large fast"]);
        assert_eq!(chosen(&[], false).len(), all.len());
        let resize = chosen(&["resize".to_owned()], false);
        assert_eq!(resize.len(), 5);
        let large = chosen(&["new-rect-large-fast".to_owned()], false);
        let names: Vec<String> = large.iter().map(Scenario::name).collect();
        assert_eq!(names, ["new rect large fast", "new rect large fast 8k"]);
        let gaming = chosen(&["8k".to_owned()], false);
        let names: Vec<String> = gaming.iter().map(Scenario::name).collect();
        assert_eq!(
            names,
            [
                "new rect large fast 8k",
                "resize corner fast 8k",
                "pen stroke fast 8k"
            ]
        );
        assert!(gaming.iter().all(|s| s.rate == GAMING_RATE));
        let pen = chosen(&["pen-stroke".to_owned()], false);
        assert_eq!(pen.len(), 3);
        assert!(chosen(&["nothing".to_owned()], false).is_empty());
        // Without the recorder: the drags only, which snip's log reports on.
        let drags = chosen(&[], true);
        assert_eq!(drags.len(), 32);
        let extractor = chosen(&["extractor".to_owned()], false);
        let names: Vec<String> = extractor.iter().map(Scenario::name).collect();
        assert_eq!(
            names,
            [
                "extractor drag slow",
                "extractor drag fast",
                "extractor drag after still slow",
                "extractor drag during no-text card slow",
                "extractor drag slow 125"
            ]
        );
        let still = chosen(&["still".to_owned()], false);
        let names: Vec<String> = still.iter().map(Scenario::name).collect();
        assert_eq!(
            names,
            [
                "region drag after still slow",
                "extractor drag after still slow",
                "region drag after still slow 125"
            ]
        );
        let office = chosen(&["125".to_owned()], false);
        assert_eq!(office.len(), 6);
        assert!(office.iter().all(|s| s.rate == OFFICE_RATE));
        assert_eq!(chosen(&["second-drag".to_owned()], false).len(), 2);
        assert!(drags.iter().all(|s| s.kind.drags()));
        assert!(chosen(&["entrance".to_owned()], true).is_empty());
    }

    /// A 125 Hz mouse at 1500 px/s, then creeping at 125 px/s: it reads slow at the creep's
    /// fourth move, once the 32 ms span holds no travel; a light 110 ms later is the one
    /// change after the travel, none during it.
    #[test]
    fn the_settle_judge_finds_the_slowing_and_the_light() {
        let mut moves: Vec<(f64, i32, i32)> =
            (0..20).map(|i| (8.0 * f64::from(i), 12 * i, 0)).collect();
        let fast_end = moves[19].0;
        moves.extend((1..=50).map(|i| (fast_end + 8.0 * f64::from(i), 228 + i, 0)));
        // 250 DIP/s at 150 %.
        let slowed = slowed_at(&moves, 32.0, 375.0);
        assert_eq!(slowed, Some(fast_end + 32.0));
        assert_eq!(slowed_at(&moves[..20], 32.0, 375.0), None);
        let lit = fast_end + 32.0 + 110.0 + 2.5;
        let times: Vec<f64> = (0..120).map(|k| -20.0 + 4.0 * f64::from(k) + 0.5).collect();
        let changed: Vec<bool> = times.iter().map(|&t| t >= lit && t < lit + 100.0).collect();
        let first = times.iter().copied().find(|&t| t >= lit);
        assert_eq!(settle(&times, &changed, (0.0, fast_end)), (0, first));
        // A frame lit during the travel is counted, and is the first change.
        let mut early = changed.clone();
        early[10] = true;
        assert_eq!(
            settle(&times, &early, (0.0, fast_end)),
            (1, Some(times[10]))
        );
        // The light's window at 240 Hz: 9.5 and 8.6 ms past the dwells pass; before the
        // dwell, or past two refreshes and 3 ms after it, fails.
        let r = 1000.0 / 240.0;
        let ok = |delay: f64, dwell: f64| {
            let (lo, hi) = settle_window(dwell, r);
            (lo..=hi).contains(&delay)
        };
        assert!(ok(59.5, ZONES_REST_MS) && ok(48.6, ZONES_DWELL_MS));
        assert!(ok(50.0, ZONES_REST_MS) && ok(61.3, ZONES_REST_MS));
        assert!(!ok(49.0, ZONES_REST_MS) && !ok(61.5, ZONES_REST_MS));
        assert!(!ok(38.0, ZONES_DWELL_MS) && !ok(51.5, ZONES_DWELL_MS));
    }

    #[test]
    fn late_and_missed_frames_are_described() {
        let r = 1000.0 / 240.0;
        // Steady, then one stamp late (6.5 ms, then 1.9 ms), then a real skip.
        let mut times: Vec<f64> = (0..10).map(|k| f64::from(k) * r).collect();
        times.push(times[9] + 6.5);
        times.push(times[10] + 1.9);
        for k in 1..=5 {
            times.push(times[11] + f64::from(k) * r);
        }
        times.push(times[16] + 2.0 * r);
        times.push(times[17] + r);
        let n = times.len();
        let s = Series {
            changed: vec![true; n],
            merged: vec![1; n],
            bursts: vec![(0.0, 1e9)],
            windows: vec![(0.0, 1e9)],
            moves: Vec::new(),
            stalls: Vec::new(),
            crossings: Vec::new(),
            quiet: 50.0,
            times,
        };
        let pacing = s.pacing(r);
        let grid = s.grid(r);
        assert_eq!((pacing.late(), grid.missed), (2, 1));
        let edges: Vec<Option<i32>> = (0..n as i32).map(|k| Some(800 + 2 * k)).collect();
        let lines = context_lines(&s, &pacing, &grid, Some(&edges), &[], r);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(
            lines[0],
            "late at 44.0 ms: gaps 4.2 / 6.5 / 1.9, merged 1/1/1, changed y/y/y, \
             edge 816→818→820→822; grid: stamp jitter, 0 missed (not counted)"
        );
        assert!(
            lines[1].starts_with("late at 75.1 ms: gaps 4.2 / 8.3 / 4.2,")
                && lines[1].ends_with("; grid: 1 missed"),
            "{}",
            lines[1]
        );
        // The pass mark counts the second only: the first was stamp jitter alone.
        let mut judged = pacing.clone();
        assert_eq!(judged.excuse_jitter(&grid), 1);
        assert_eq!(judged.late(), 1);
        // The one that counts names the SendInput call that stalled in its gap.
        let b = s.times[judged.late_after_at[0]];
        let stalled = Series {
            stalls: vec![(b - 3.0, b - 0.5)],
            ..s
        };
        let lines = context_lines(&stalled, &judged, &grid, None, &[], r);
        assert!(
            lines[0].ends_with("(not counted)")
                && lines[1].ends_with(&format!(
                    "; grid: 1 missed; in a SendInput stall (2.5 ms at {:.1})",
                    b - 3.0
                )),
            "{lines:?}"
        );
    }
    #[test]
    fn the_recording_s_first_frame_is_the_reference_not_a_change() {
        let (a, b) = (vec![1u64, 2], vec![1u64, 3]);
        let frames = [&a, &a, &b, &b];
        assert_eq!(
            changed_frames(frames.into_iter()),
            [false, false, true, false]
        );
    }

    #[test]
    fn zones_hover_unfocused_crossings_include_pattern_panel_seams() {
        // W1 on 3840x2160 at 150%: [1190, 1804). At 150% `panels.rs` uses a 72 px vertical
        // cut margin (48 * 150 / 100), so internal 256-px seams 1280 and 1536 can be cut,
        // while 1792 (only 12 px from 1804) must NOT count as a panel seam.
        let parts = [Rect {
            left: 1190,
            top: 907,
            right: 1804,
            bottom: 1339,
        }];
        let moves: Vec<(i64, i32, i32)> = (1000..=1820).map(|x| (i64::from(x), x, 1123)).collect();
        let got = zone_crossings(&parts, 0, 150, 1000, &moves);
        assert_eq!(got, vec![1190, 1280, 1536, 1804]);
    }

    #[test]
    fn trace_target_edges_override_fallback_panel_seams() {
        let csv = "window,frame,signal_qpc,guard_next_vblank_qpc,guard_check_qpc,guard_waited,\
                   guard_until_qpc,paint_start_qpc,present_done_qpc,commit_done_qpc,present_id,\
                   present_count,present_refresh_count,sync_refresh_count,sync_qpc,\
                   comp_next_frame_qpc,kind,marks_begun_qpc,marks_painted_qpc,highlight,\
                   layers_only,sync_interval,idle_qpc,highlight_left,highlight_right\n\
                   # session qpc_freq=10000000\n\
                   0,0,,,,,,100,,110,,,,,,,free,,,1,1,,110,1190,1536\n\
                   0,1,,,,,,200,,210,,,,,,,free,,,1,1,,210,1536,1804\n";
        let trace = an::frame_trace(csv);
        let sweep: Vec<(i64, i32)> = (1000..=1820).map(|x| (i64::from(x), x)).collect();
        let fallback = vec![1190, 1280, 1536, 1804];
        // Real traced targets only split at 1536 (not 1280 or 1792), so crossings match the
        // actual traced boundaries rather than fallback seam heuristics.
        let got = trace_or_fallback_crossings(&trace, Some(&(1000, sweep)), &fallback);
        assert_eq!(got, vec![1190, 1536, 1804]);
    }

    #[test]
    fn pin_zoom_accepts_single_frame_notches_and_rejects_no_change() {
        use snip_e2e::recorder::Frame;
        use snip_geometry::{Monitor, MonitorId};

        let clock = Qpc::new();
        let refresh = 1000.0 / 240.0;
        let p = Rect {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        };
        let mon = Monitor {
            id: MonitorId(0),
            bounds: p,
            scale_percent: 150,
            hdr: false,
        };
        let geo = Geo {
            p,
            scale: 150,
            vb: p,
            bar: crate::capture_bar_model(&mon),
            park: (100, 100),
            rows: vec![100],
            parts: Vec::new(),
        };
        let make_frame = |ms: f64, hash: u64| Frame {
            qpc: clock.ticks(ms),
            accumulated: 1,
            hashes: vec![hash],
            runs: Vec::new(),
            beside: Vec::new(),
            edges: Vec::new(),
            means: Vec::new(),
            busy_us: 100,
        };

        // 12 discrete wheel notches 80 ms apart (> 50 ms quiet), each landing cleanly in
        // one frame: `an::bursts` drops every 1-frame burst, so `series.bursts` is empty,
        // yet the pin zoomed on every notch and the scenario must pass.
        let mut zoomed = Outcome::new(Scenario {
            kind: Kind::PinZoom,
            speed: 0.0,
            rate: MOUSE_RATE,
        });
        zoomed.recording.frames.push(make_frame(0.0, 1));
        for k in 1..=12u64 {
            zoomed
                .recording
                .frames
                .push(make_frame(80.0 * k as f64, k + 1));
        }
        let s = Series::new(&zoomed, &clock, refresh);
        assert!(s.bursts.is_empty());
        let row = analyse(&zoomed, &s, &clock, refresh, refresh, &geo);
        assert!(
            row.pass,
            "single-frame pin zoom notches should pass, got reasons: {:?}",
            row.reasons
        );

        // If every recorded frame has the same hash, nothing changed and it must still fail.
        let mut still = Outcome::new(Scenario {
            kind: Kind::PinZoom,
            speed: 0.0,
            rate: MOUSE_RATE,
        });
        for k in 0..=12u64 {
            still.recording.frames.push(make_frame(80.0 * k as f64, 1));
        }
        let s_still = Series::new(&still, &clock, refresh);
        let row_still = analyse(&still, &s_still, &clock, refresh, refresh, &geo);
        assert!(!row_still.pass);
        assert!(
            row_still
                .reasons
                .iter()
                .any(|r| r == "nothing changed on screen while measured"),
            "{:?}",
            row_still.reasons
        );

        // A continuous scenario with only isolated single-frame changes must still fail.
        let mut drag = Outcome::new(Scenario {
            kind: Kind::PinDrag,
            speed: SLOW,
            rate: MOUSE_RATE,
        });
        drag.recording.frames.push(make_frame(0.0, 1));
        drag.recording.frames.push(make_frame(80.0, 2));
        let s_drag = Series::new(&drag, &clock, refresh);
        let row_drag = analyse(&drag, &s_drag, &clock, refresh, refresh, &geo);
        assert!(!row_drag.pass);
        assert!(
            row_drag
                .reasons
                .iter()
                .any(|r| r == "nothing changed on screen while measured"),
            "{:?}",
            row_drag.reasons
        );
    }
}
