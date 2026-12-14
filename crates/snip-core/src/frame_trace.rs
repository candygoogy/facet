//! An opt-in trace of each frame the overlay presents (a drag of the selection, a markup
//! stroke, a press on a control, and with no button held: the bars' hover blends, the
//! colour picker's moves, the highlight, the animations), to tell why one is shown a
//! refresh late: when its frame signal came against the display's refreshes, when it was
//! painted and presented, and which refresh showed it.
//!
//! Frames with no button held are traced since 2026-12-11: the single late frames of
//! `cargo xtask smooth`'s hover bar and picker scenarios had no trace to tell the
//! overlay's lateness from the compositor's (the drags' were the compositor's, on the PC's
//! 4 s input stalls).
//!
//! Off unless the environment variable [`TRACE_VAR`] names a file when snip starts (read
//! once). Off, it costs one look at a flag per frame and per turn of the loop. On, the
//! overlay keeps one line per such frame in memory, and writes the lines when the press
//! ends or the overlay closes: no file I/O between a frame signal and its present. The file is opened once per overlay session, at its first write, and
//! appended to (created when missing). It holds only numbers.
//!
//! The file is CSV. When it is empty, it starts with the column line ([`COLUMNS`]); each
//! session's lines follow a line `# session qpc_freq=<ticks a second>`. Every time is a raw
//! `QueryPerformanceCounter` value; an empty field is a value not known:
//!
//! - `window`: the overlay window (one per monitor); `frame`: this trace's running number
//!   of that window's traced frames in the session.
//! - `signal_qpc`: when the loop's wait returned the frame signal this frame went out on
//!   (or when the paint itself took the signal).
//! - `guard_next_vblank_qpc`: the refresh after the signal, as the vblank guard's clock
//!   predicted it ([`crate::vblank_guard`]). `guard_check_qpc`: when the guard looked at
//!   this frame (empty if it did not); `guard_waited` 1 when it made the frame wait,
//!   `guard_until_qpc` until when.
//! - `paint_start_qpc`, `present_done_qpc` (the marks layer's present returned),
//!   `commit_done_qpc` (the layers' commit returned; empty when nothing was committed).
//! - `present_id`: the swap chain's number of this frame's present (`GetLastPresentCount`,
//!   right after it), as `present_count` numbers the presents shown.
//! - The swap chain's statistics sampled after the frame (`DXGI_FRAME_STATISTICS`):
//!   `present_count` (the last present shown), `present_refresh_count` (the refresh it was
//!   shown at), `sync_refresh_count` and `sync_qpc` (the last refresh sampled, and when).
//! - `comp_next_frame_qpc`: the desktop compositor's estimate of its next frame, asked after
//!   the frame (`IDCompositionDevice::GetFrameStatistics`). Asked only when
//!   [`COMPOSITOR_VAR`] is `1` as well (one more call per frame); otherwise empty.
//! - `kind`: what the held button does ([`TraceKind`]): `select` (a drag of the selection:
//!   a new one, a resize, a move), `markup` (a quick markup tool, its toolbar or flyout:
//!   pen, highlighter, shapes, blur and pixelate), `other` (the capture bar, a QR chip, a
//!   press that only closed a menu) or `free` (no button held). After the older files'
//!   columns, so their readers, which had no such column and traced drags of the selection
//!   alone, keep working; a reader that does not know `free` leaves those rows out.
//! - `marks_begun_qpc`, `marks_painted_qpc`: when the marks layer's drawing had begun (its
//!   buffer acquired) and was finished (drawn and flushed), before its present; empty when
//!   that layer drew nothing. With `paint_start_qpc` and `present_done_qpc` they tell a slow
//!   frame's acquire, drawing and present apart.
//! - `highlight`: 1 on the frame that brings a highlight other than the one shown (Window
//!   mode, Rectangle mode's zones: the pointer crossed into another window or zone).
//! - `layers_only`: 1 on a frame where no layer presented or was due, and only the
//!   compositor's layers changed (the zone line and the light's bands in flight, or a
//!   crossing while the bars' acrylic holds the light): it presented nothing, and
//!   `paint_start_qpc` and `commit_done_qpc` are when its commit was called and returned.
//!   Traced since 2026-12-13: `cargo xtask smooth`'s window sweeps had no trace of the
//!   frames that show a crossing, so a crossing the recorder fetched late could not be told
//!   from one Facet committed late. These rows share no present with the swap chain's.
//! - `sync_interval`: DXGI `SyncInterval` passed to `Present` / `Present1` (`0` for immediate,
//!   `1` for vblank-synced, empty when no marks present ran such as `layers_only`).
//!
//! The Text extractor's "no text" toast is painted in the marks layer, so its frames during
//! a press are traced with the press's. snip's own transient windows (the "copied" toast,
//! the corner card) present nothing while they move (the compositor moves and fades the
//! window), so they have no frames to trace.

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use snip_render::SwapSample;
use tracing::warn;

/// The environment variable that turns the trace on: the path of the file it appends to.
/// Read only in builds with the `test-hooks` feature, as [`COMPOSITOR_VAR`].
#[cfg(feature = "test-hooks")]
pub(crate) const TRACE_VAR: &str = "SNIP_FRAME_TRACE";
/// The environment variable that, set to `1` beside [`TRACE_VAR`], fills the
/// `comp_next_frame_qpc` column.
#[cfg(feature = "test-hooks")]
pub(crate) const COMPOSITOR_VAR: &str = "SNIP_FRAME_TRACE_COMPOSITOR";
/// The column line.
pub(crate) const COLUMNS: &str = "window,frame,signal_qpc,guard_next_vblank_qpc,\
guard_check_qpc,guard_waited,guard_until_qpc,paint_start_qpc,present_done_qpc,\
commit_done_qpc,present_id,present_count,present_refresh_count,sync_refresh_count,sync_qpc,\
comp_next_frame_qpc,kind,marks_begun_qpc,marks_painted_qpc,highlight,layers_only,sync_interval";
/// Lines kept ready for a session, so a press's frames seldom grow the buffer: about a
/// minute of dragging at 240 Hz.
const RESERVE: usize = 16_384;

/// The trace's file, when [`TRACE_VAR`] names one. Read once.
fn path() -> Option<&'static Path> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| {
        let path = trace_path(snip_win::test_var_os!(TRACE_VAR));
        if path.is_some() {
            warn!("overlay: the frame trace is on");
        }
        path
    })
    .as_deref()
}

/// The file the variable's value (`None` when unset) names; none when it is empty.
fn trace_path(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Whether the trace is on.
pub(crate) fn on() -> bool {
    path().is_some()
}

/// Whether the trace asks the compositor for its next frame after each frame: only when it
/// is on and [`COMPOSITOR_VAR`] is `1`. Read once.
pub(crate) fn compositor_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| on() && compositor_wanted(snip_win::test_var_os!(COMPOSITOR_VAR)))
}

/// Whether the compositor variable's value (`None` when unset) asks for its column.
fn compositor_wanted(value: Option<std::ffi::OsString>) -> bool {
    value.is_some_and(|v| v == "1")
}

/// What the vblank guard did with a frame's signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GuardLook {
    /// When it looked.
    pub at: i64,
    /// Until when it made the frame wait; `None` when it did not.
    pub until: Option<i64>,
}

/// What the held button of a traced frame does: its `kind` column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TraceKind {
    /// A drag of the selection: a new one, a resize or a move.
    #[default]
    Select,
    /// Quick markup's: a drawing tool's stroke or drag, its toolbar or a flyout.
    Markup,
    /// Any other press: the capture bar, a QR chip, one that only closed a menu.
    Other,
    /// No button held: a hover blend, a move of the colour picker, the highlight, an
    /// animation.
    Free,
}

impl TraceKind {
    /// The column's word.
    fn name(self) -> &'static str {
        match self {
            TraceKind::Select => "select",
            TraceKind::Markup => "markup",
            TraceKind::Other => "other",
            TraceKind::Free => "free",
        }
    }
}

/// One traced frame: one line of the trace (see the module's notes for each column).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TraceRow {
    pub window: usize,
    pub frame: u64,
    pub signal_qpc: Option<i64>,
    pub guard_next_vblank_qpc: Option<i64>,
    pub guard: Option<GuardLook>,
    pub paint_start_qpc: i64,
    pub present_done_qpc: Option<i64>,
    pub commit_done_qpc: Option<i64>,
    pub present_id: Option<u32>,
    pub sample: Option<SwapSample>,
    pub comp_next_frame_qpc: Option<i64>,
    pub kind: TraceKind,
    pub marks_begun_qpc: Option<i64>,
    pub marks_painted_qpc: Option<i64>,
    pub highlight: bool,
    pub layers_only: bool,
    pub sync_interval: Option<u8>,
}

impl TraceRow {
    /// Appends the row's line, with its line end, to `out`.
    fn write_line(&self, out: &mut String) {
        fn field<T: std::fmt::Display>(out: &mut String, v: Option<T>) {
            out.push(',');
            if let Some(v) = v {
                let _ = write!(out, "{v}");
            }
        }
        let s = self.sample;
        let _ = write!(out, "{},{}", self.window, self.frame);
        field(out, self.signal_qpc);
        field(out, self.guard_next_vblank_qpc);
        field(out, self.guard.map(|g| g.at));
        field(
            out,
            Some(u8::from(self.guard.is_some_and(|g| g.until.is_some()))),
        );
        field(out, self.guard.and_then(|g| g.until));
        field(out, Some(self.paint_start_qpc));
        field(out, self.present_done_qpc);
        field(out, self.commit_done_qpc);
        field(out, self.present_id);
        field(out, s.map(|s| s.present_count));
        field(out, s.map(|s| s.present_refresh_count));
        field(out, s.map(|s| s.sync_refresh_count));
        field(out, s.map(|s| s.sync_qpc));
        field(out, self.comp_next_frame_qpc);
        field(out, Some(self.kind.name()));
        field(out, self.marks_begun_qpc);
        field(out, self.marks_painted_qpc);
        field(out, Some(u8::from(self.highlight)));
        field(out, Some(u8::from(self.layers_only)));
        field(out, self.sync_interval);
        out.push('\n');
    }
}

/// One overlay session's trace: its lines not yet written, and the file once opened.
#[derive(Debug)]
pub(crate) struct FrameTrace {
    path: &'static Path,
    /// `QueryPerformanceCounter` ticks a second, for the session's line.
    freq: i64,
    file: Option<File>,
    /// The file could not be opened or written: the session traces nothing more.
    failed: bool,
    rows: Vec<TraceRow>,
    /// Each window's traced frames so far.
    frames: Vec<u64>,
}

impl FrameTrace {
    /// The trace of a new overlay session; `None` when the trace is off.
    pub(crate) fn for_session(freq: i64) -> Option<FrameTrace> {
        Some(FrameTrace {
            path: path()?,
            freq,
            file: None,
            failed: false,
            rows: Vec::with_capacity(RESERVE),
            frames: Vec::new(),
        })
    }

    /// The number of `window`'s next traced frame.
    pub(crate) fn next_frame(&mut self, window: usize) -> u64 {
        if self.frames.len() <= window {
            self.frames.resize(window + 1, 0);
        }
        let n = self.frames[window];
        self.frames[window] += 1;
        n
    }

    /// Keeps a frame's line until the next [`FrameTrace::flush`].
    pub(crate) fn push(&mut self, row: TraceRow) {
        if !self.failed {
            self.rows.push(row);
        }
    }

    /// Writes the lines kept, opening the file at the session's first write. Call it when
    /// a press ends; the session's end does it too.
    pub(crate) fn flush(&mut self) {
        if self.rows.is_empty() || self.failed {
            return;
        }
        if let Err(e) = self.write_rows() {
            warn!(error = %e, "overlay: the frame trace could not be written; it stops");
            self.failed = true;
        }
        self.rows.clear();
    }

    fn write_rows(&mut self) -> std::io::Result<()> {
        let mut out = String::with_capacity(self.rows.len() * 128 + COLUMNS.len() + 64);
        if self.file.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.path)?;
            if file.metadata()?.len() == 0 {
                out.push_str(COLUMNS);
                out.push('\n');
            }
            let _ = writeln!(out, "# session qpc_freq={}", self.freq);
            self.file = Some(file);
        }
        for row in &self.rows {
            row.write_line(&mut out);
        }
        match &mut self.file {
            Some(file) => file.write_all(out.as_bytes()),
            None => Ok(()),
        }
    }
}

impl Drop for FrameTrace {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_one_line_of_the_columns_and_the_trace_is_off_unless_named() {
        let row = TraceRow {
            window: 1,
            frame: 7,
            signal_qpc: Some(1_000),
            guard_next_vblank_qpc: Some(1_400),
            guard: Some(GuardLook {
                at: 1_010,
                until: Some(1_401),
            }),
            paint_start_qpc: 1_402,
            present_done_qpc: Some(1_405),
            commit_done_qpc: None,
            present_id: Some(42),
            sample: Some(SwapSample {
                present_count: 41,
                present_refresh_count: 300,
                sync_refresh_count: 301,
                sync_qpc: 1_399,
            }),
            comp_next_frame_qpc: None,
            kind: TraceKind::Markup,
            marks_begun_qpc: Some(1_403),
            marks_painted_qpc: Some(1_404),
            highlight: false,
            layers_only: false,
            sync_interval: Some(1),
        };
        let mut line = String::new();
        row.write_line(&mut line);
        assert_eq!(
            line,
            "1,7,1000,1400,1010,1,1401,1402,1405,,42,41,300,301,1399,,markup,1403,1404,0,0,1\n"
        );
        // Immediate present (`sync_interval = 0`) vs layers-only (`sync_interval = None`).
        let mut imm = String::new();
        TraceRow {
            sync_interval: Some(0),
            ..TraceRow::default()
        }
        .write_line(&mut imm);
        assert!(imm.ends_with(",0,0,0\n"));
        let mut layers = String::new();
        TraceRow {
            layers_only: true,
            sync_interval: None,
            ..TraceRow::default()
        }
        .write_line(&mut layers);
        assert!(layers.ends_with(",0,1,\n"));
        // The kind follows the older file's columns.
        assert!(COLUMNS.contains(",comp_next_frame_qpc,kind,"));
        assert!(COLUMNS.ends_with(",layers_only,sync_interval"));
        assert_eq!(
            line.trim_end().split(',').count(),
            COLUMNS.split(',').count()
        );
        // A frame the guard let through, and one it never looked at.
        let mut through = String::new();
        TraceRow {
            guard: Some(GuardLook { at: 5, until: None }),
            ..TraceRow::default()
        }
        .write_line(&mut through);
        TraceRow::default().write_line(&mut through);
        TraceRow {
            kind: TraceKind::Other,
            ..TraceRow::default()
        }
        .write_line(&mut through);
        TraceRow {
            kind: TraceKind::Free,
            ..TraceRow::default()
        }
        .write_line(&mut through);
        assert_eq!(
            through,
            "0,0,,,5,0,,0,,,,,,,,,select,,,0,0,\n0,0,,,,0,,0,,,,,,,,,select,,,0,0,\n\
             0,0,,,,0,,0,,,,,,,,,other,,,0,0,\n0,0,,,,0,,0,,,,,,,,,free,,,0,0,\n"
        );
        // Off by default: unset or empty names no file.
        assert_eq!(trace_path(None), None);
        assert_eq!(trace_path(Some("".into())), None);
        assert_eq!(
            trace_path(Some("D:/t.csv".into())),
            Some(PathBuf::from("D:/t.csv"))
        );
        // The compositor's column only for `1`.
        assert!(compositor_wanted(Some("1".into())));
        assert!(!compositor_wanted(None));
        assert!(!compositor_wanted(Some("".into())));
        assert!(!compositor_wanted(Some("0".into())));
    }
}
