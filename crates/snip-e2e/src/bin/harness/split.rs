//! `harness split` (`cargo xtask smooth --split`): backlog row 6, read from composited
//! frames (`snip_e2e::split` has the method).
//!
//! **Split check.** Two rectangle drags in Rectangle mode, held for their whole length:
//! `SE` from an anchor near the top-left (the right and bottom edges move), `NW` from one
//! near the bottom-right (the left and top edges move). Each, with the button down, sweeps
//! the pointer at 1000 moves a second: across and back three times at 4000 and 8000 px/s,
//! up and down the same, diagonally at 8000, then jumps (one move hundreds of pixels long,
//! held 40 ms, and back) across, up and down, diagonally. Desktop Duplication takes every
//! frame; on five rows across the selection's vertical edges and five columns across its
//! horizontal ones (one outline width apart, so some cross a dash and some a gap), every
//! frame gives each edge's gap between the dim's edge and the outline's
//! ([`an::edge_gap`]). A frame with any gap other than 0 on any edge is a split. The still
//! edges are read too, as a control.
//!
//! **Zones** (not judged): Rectangle mode with `zones_light = "always"`, the pointer across
//! the pattern's four windows and back at 4000 px/s, and once at 500, the same rows across
//! the lit window's edges. The zone line and the bands share one commit, so they cannot
//! split; the line closes in from up to its appear distance outside when a zone lights, and
//! its fade and the light's cover go their own way, so gaps there are listed, not judged.
//!
//! **Entrance check.** 24 openings (Win+Shift+S, the pointer parked), each recorded from
//! before the key to 700 ms after; every frame gives the mean of a block round the capture
//! bar's final place (holding the whole bar through its slide) and of the same rows beside
//! it, outside its shadow, each as a share of the pattern's. [`an::entrance`] flags, over the first 16 frames from the first
//! change, a frame with the bar up over a reference still undimmed, the bar's region
//! stepping back, or the dim's fade stepping back.
//!
//! The exit code is 0 only when the split check read enough frames and found no split, and
//! no entrance was flagged. Everything happens over `pattern.exe`, checked before each
//! recording; only positions and means are kept, no picture; nothing is captured (Esc
//! closes each overlay); snip runs from the scratch folder after its isolation is checked
//! ([`Ctx::start_snip`]), which is deleted afterwards.

use std::fmt::Write as _;
use std::time::Duration;

use snip_e2e::recorder::{Frame, Job, Line, Recorder, Recording, Strip};
use snip_e2e::split::{self as an, EdgeRead, Entrance, Tally};
use snip_e2e::sys;

use super::smooth::{self as sm, Geo, Step};
use super::{Args, Ctx};

/// Rows (and columns) across each edge.
const LINES: usize = 5;
/// The faster sweeps, px/s.
const HARD: f64 = 8000.0;
/// A jump: one move.
const JUMP: f64 = 1.0e9;
/// After each group of moves, for its last frames to come.
const SETTLE_MS: f64 = 120.0;
const ENTRANCES: usize = 24;
const ENTRANCE_FRAMES: usize = 16;
/// The pattern's channel along a line lies in this range, so dimmed and lit are far apart.
const BRIGHT: std::ops::RangeInclusive<u8> = 180..=240;
/// A sweep group's moving edge must be read on at least this share of its frames for the
/// check to count.
const READ_SHARE: f64 = 0.5;

/// One drag of the split check.
struct Drag {
    name: &'static str,
    anchor: (i32, i32),
    /// The pointer's x and y: (near the anchor, far from it); it starts at both far ends.
    xs: (i32, i32),
    ys: (i32, i32),
    /// The rows across the vertical edges, and the span they cover.
    rows: Vec<i32>,
    row_span: (i32, i32),
    /// The columns across the horizontal edges, and the span they cover.
    cols: Vec<i32>,
    col_span: (i32, i32),
    /// A point always inside the selection, near the anchor: where each line's near edge
    /// ends and its far edge begins ([`an::read_line`]).
    inside: (i32, i32),
    /// Left, right, top, bottom: which move.
    moving: [bool; 4],
}

const EDGE_NAMES: [&str; 4] = ["left", "right", "top", "bottom"];

impl Drag {
    fn start(&self) -> (i32, i32) {
        (self.xs.1, self.ys.1)
    }
}

/// `count` lines `step` apart from `from` on in direction `dir` (+1 or -1), the first group
/// whose pattern `value` is in [`BRIGHT`] on all of them, in increasing order.
fn bright_group(from: i32, dir: i32, step: i32, value: impl Fn(i32) -> u8) -> Vec<i32> {
    for i in 0..512 {
        let start = from + dir * i;
        let mut group: Vec<i32> = (0..LINES as i32).map(|k| start + dir * k * step).collect();
        if group.iter().all(|&v| BRIGHT.contains(&value(v))) {
            group.sort_unstable();
            return group;
        }
    }
    Vec::new()
}

fn drags(ctx: &Ctx, geo: &Geo) -> Result<Vec<Drag>, String> {
    let (w, h) = (geo.p.width() as i32, geo.p.height() as i32);
    let m = geo.margin();
    let reach = geo.px(40.0);
    // The size label sits above the top-left corner: the columns keep clear of it.
    let label = geo.px(200.0);
    let step = geo.px(2.0).max(1);
    let top = geo.top_min() + reach;
    let green = |y: i32| ctx.expected(0, y)[1];
    let blue = |x: i32| ctx.expected(x, 0)[0];
    let first = |v: &[i32]| v.first().copied().unwrap_or(0);
    let last = |v: &[i32]| v.last().copied().unwrap_or(0);

    let a = (w * 12 / 100, top.max(h * 15 / 100));
    let rows = bright_group(a.1 + m, 1, step, green);
    let cols = bright_group(a.0 + label, 1, step, blue);
    let xs = (
        (a.0 + w * 25 / 100).max(last(&cols) + m),
        (a.0 + w * 60 / 100).min(w - m),
    );
    let ys = (
        (a.1 + h * 25 / 100).max(last(&rows) + m),
        (a.1 + h * 60 / 100).min(h - m),
    );
    let se = Drag {
        name: "SE",
        anchor: a,
        xs,
        ys,
        row_span: ((a.0 - reach).max(0), (xs.1 + reach).min(w)),
        col_span: ((a.1 - reach).max(0), (ys.1 + reach).min(h)),
        rows,
        cols,
        inside: (a.0 + reach, a.1 + reach),
        moving: [false, true, false, true],
    };

    let b = (w * 88 / 100, (h * 90 / 100).min(h - m));
    let rows = bright_group(b.1 - m, -1, step, green);
    let cols = bright_group(b.0 - m, -1, step, blue);
    let xs = (
        (b.0 - w * 25 / 100).min(first(&cols) - label),
        (b.0 - w * 60 / 100).max(m),
    );
    let ys = (
        (b.1 - h * 25 / 100).min(first(&rows) - m),
        (b.1 - h * 60 / 100).max(top),
    );
    let nw = Drag {
        name: "NW",
        anchor: b,
        xs,
        ys,
        row_span: ((xs.1 - reach).max(0), (b.0 + reach).min(w)),
        col_span: ((ys.1 - reach).max(0), (b.1 + reach).min(h)),
        rows,
        cols,
        inside: (b.0 - reach, b.1 - reach),
        moving: [true, false, true, false],
    };
    let least = geo.px(150.0);
    for d in [&se, &nw] {
        if d.rows.len() != LINES
            || d.cols.len() != LINES
            || (d.xs.1 - d.xs.0).abs() < least
            || (d.ys.1 - d.ys.0).abs() < least
        {
            return Err(format!(
                "no room for the {} drag on a {w}x{h} monitor: x {:?}, y {:?}, rows {:?}, \
                 columns {:?}",
                d.name, d.xs, d.ys, d.rows, d.cols
            ));
        }
    }
    Ok(vec![se, nw])
}

/// The groups of moves of a drag, each with its name, from its start corner.
fn sweeps(d: &Drag) -> Vec<(&'static str, Vec<Step>)> {
    let s = d.start();
    let across = (d.xs.0, d.ys.1);
    let up_down = (d.xs.1, d.ys.0);
    let both = (d.xs.0, d.ys.0);
    let there_back = |to: (i32, i32), speed: f64| -> Vec<Step> {
        (0..3)
            .flat_map(|_| [Step::Move(to, speed), Step::Move(s, speed)])
            .chain([Step::Hold(SETTLE_MS)])
            .collect()
    };
    let jumps = |to: (i32, i32)| -> Vec<Step> {
        (0..3)
            .flat_map(|_| {
                [
                    Step::Move(to, JUMP),
                    Step::Hold(40.0),
                    Step::Move(s, JUMP),
                    Step::Hold(40.0),
                ]
            })
            .chain([Step::Hold(SETTLE_MS)])
            .collect()
    };
    vec![
        ("across 4000", there_back(across, sm::FAST)),
        ("across 8000", there_back(across, HARD)),
        ("up-down 4000", there_back(up_down, sm::FAST)),
        ("up-down 8000", there_back(up_down, HARD)),
        ("diagonal 8000", there_back(both, HARD)),
        ("jumps across", jumps(across)),
        ("jumps up-down", jumps(up_down)),
        ("jumps diagonal", jumps(both)),
    ]
}

/// The job for lines at `rows` over `row_span` and `cols` over `col_span`, rows first;
/// `inside`, if known, a point inside the hole on all of them.
fn line_job(
    ctx: &Ctx,
    rows: &[i32],
    row_span: (i32, i32),
    cols: &[i32],
    col_span: (i32, i32),
    inside: Option<(i32, i32)>,
) -> Job {
    let mut job = Job::default();
    let within = |at: i32, (a, b): (i32, i32)| (a..b).contains(&at).then(|| (at - a) as usize);
    for &y in rows {
        let (x0, x1) = row_span;
        job.strips
            .push(Strip::row(x0 as u32, y as u32, (x1 - x0) as u32));
        job.lines.push(Line {
            strip: job.strips.len() - 1,
            expected: (x0..x1).map(|x| ctx.expected(x, y)).collect(),
            channel: 1,
            inside: inside.and_then(|p| within(p.0, row_span)),
        });
    }
    for &x in cols {
        let (y0, y1) = col_span;
        job.strips.push(Strip {
            x: x as u32,
            y: y0 as u32,
            w: 1,
            h: (y1 - y0) as u32,
        });
        job.lines.push(Line {
            strip: job.strips.len() - 1,
            expected: (y0..y1).map(|y| ctx.expected(x, y)).collect(),
            channel: 0,
            inside: inside.and_then(|p| within(p.1, col_span)),
        });
    }
    job
}

/// One frame's gaps on the left, right, top and bottom edges: the first `rows` lines are
/// rows, the rest columns.
fn frame_gaps(f: &Frame, rows: usize) -> [Option<i32>; 4] {
    let side = |lines: &[[EdgeRead; 2]], s: usize| {
        let reads: Vec<EdgeRead> = lines.iter().map(|e| e[s]).collect();
        an::edge_gap(&reads)
    };
    let (r, c) = f.edges.split_at(rows.min(f.edges.len()));
    [side(r, 0), side(r, 1), side(c, 0), side(c, 1)]
}

struct Run<'a> {
    ctx: &'a Ctx,
    pid: u32,
    geo: &'a Geo,
    rec: &'a Recorder,
}

/// What one drag recorded: each group's name and span (ticks), and the frames.
struct DragDone {
    groups: Vec<(&'static str, i64, i64)>,
    rec: Recording,
}

impl Run<'_> {
    fn begin(&self, job: Job) -> Result<(), String> {
        self.ctx.pattern_shown()?;
        self.rec.begin(job)
    }

    fn drag(&self, d: &Drag) -> Result<DragDone, String> {
        let clock = &self.ctx.clock;
        sm::open_overlay(self.ctx, self.pid, self.geo)?;
        sm::place(d.anchor, 120);
        sm::play(
            clock,
            d.anchor,
            &[
                Step::Down,
                Step::Move(d.start(), sm::SETUP_SPEED),
                Step::Hold(200.0),
            ],
            sm::MOUSE_RATE,
        );
        let groups = sweeps(d);
        let steps: Vec<Step> = groups.iter().flat_map(|(_, s)| s.iter().copied()).collect();
        let started = self.begin(line_job(
            self.ctx,
            &d.rows,
            d.row_span,
            &d.cols,
            d.col_span,
            Some(d.inside),
        ));
        let played = started.map(|()| sm::play(clock, d.start(), &steps, sm::MOUSE_RATE));
        std::thread::sleep(Duration::from_millis(150));
        let rec = played
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|_| self.rec.end());
        sm::play(clock, d.start(), &[Step::Up], sm::MOUSE_RATE);
        let played = played?;
        let rec = rec?;
        let end = rec
            .frames
            .last()
            .map_or(clock.now(), |f| f.qpc.max(clock.now()));
        // Each group's first move, in the order played.
        let mut segment = 0;
        let mut starts = Vec::new();
        for (name, s) in &groups {
            let first = played
                .segments
                .get(segment)
                .and_then(|&(a, _)| played.moves.get(a))
                .map_or(end, |m| m.0);
            starts.push((*name, first));
            segment += s.iter().filter(|s| matches!(s, Step::Move(..))).count();
        }
        let spans = starts
            .iter()
            .enumerate()
            .map(|(i, &(name, a))| (name, a, starts.get(i + 1).map_or(end, |n| n.1)))
            .collect();
        Ok(DragDone { groups: spans, rec })
    }

    /// The zones sweep: the frames, and the lines' rows.
    fn zones(&self) -> Result<(Recording, usize), String> {
        let geo = self.geo;
        let parts = &geo.parts;
        let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
            return Err("pattern.exe --windows shows no extra window".to_owned());
        };
        let (top, bottom) = (
            parts.iter().map(|r| r.top).max().unwrap_or(0),
            parts.iter().map(|r| r.bottom).min().unwrap_or(0),
        );
        let step = geo.px(2.0).max(1);
        let rows = bright_group((top + bottom) / 2, 1, step, |y| self.ctx.expected(0, y)[1]);
        if rows.len() != LINES || rows.last().is_some_and(|&y| y >= bottom - geo.margin()) {
            return Err(format!(
                "no bright rows across the pattern's windows: {rows:?}"
            ));
        }
        let y = (top + bottom) / 2;
        let a = (first.left - geo.px(60.0), y);
        let b = (last.right + geo.px(60.0), y);
        sm::open_overlay(self.ctx, self.pid, geo)?;
        sm::place(a, 300);
        let w = geo.p.width() as i32;
        self.begin(line_job(self.ctx, &rows, (0, w), &[], (0, 0), None))?;
        let steps = [
            Step::Move(b, sm::FAST),
            Step::Hold(300.0),
            Step::Move(a, sm::FAST),
            Step::Hold(300.0),
            Step::Move(b, sm::SLOW),
            Step::Hold(300.0),
        ];
        sm::play(&self.ctx.clock, a, &steps, sm::MOUSE_RATE);
        Ok((self.rec.end()?, rows.len()))
    }

    /// The entrance job: a block round the capture bar's final place, tall enough to hold
    /// the whole bar wherever its slide takes it (mean 0), and the same rows beside it,
    /// outside its shadow (the rest); the pattern's mean over each.
    fn entrance_job(&self) -> Result<(Job, Vec<f64>), String> {
        let geo = self.geo;
        let bar = geo.bar.rect;
        let w = geo.p.width() as i32;
        let pad = geo.px(56.0);
        let side = geo.px(160.0);
        let edge = geo.px(8.0);
        // It slides in from 8 DIPs above and lands 5 past its place.
        let (y0, y1) = ((bar.top - geo.px(10.0)).max(0), bar.bottom + geo.px(7.0));
        let mut job = Job::default();
        let mut expected = Vec::new();
        let mut block = |job: &mut Job, x0: i32, x1: i32| {
            job.strips.push(Strip {
                x: x0 as u32,
                y: y0 as u32,
                w: (x1 - x0) as u32,
                h: (y1 - y0) as u32,
            });
            job.means.push(job.strips.len() - 1);
            let mut sum = 0u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = self.ctx.expected(x, y);
                    sum += u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]);
                }
            }
            expected.push(sum as f64 / (3.0 * f64::from((x1 - x0) * (y1 - y0)).max(1.0)));
        };
        block(&mut job, bar.left, bar.right);
        let (l0, l1) = ((bar.left - pad - side).max(edge), bar.left - pad);
        let (r0, r1) = (bar.right + pad, (bar.right + pad + side).min(w - edge));
        if l1 - l0 >= 32 {
            block(&mut job, l0, l1);
        }
        if r1 - r0 >= 32 {
            block(&mut job, r0, r1);
        }
        if job.means.len() < 2 {
            return Err(format!("no room beside the capture bar at {bar:?}"));
        }
        Ok((job, expected))
    }

    /// Opens the overlay `ENTRANCES` times; each entrance's bar and reference series.
    fn entrances(&self) -> Result<Vec<Series>, String> {
        let (job, pattern) = self.entrance_job()?;
        let clock = &self.ctx.clock;
        let mut out = Vec::new();
        for i in 0..ENTRANCES {
            sm::wait_idle(self.pid, false);
            sm::place(self.geo.park, 150);
            self.ctx.ready_to_trigger()?;
            self.begin(job.clone())?;
            let pressed = sys::press_win_shift_s(clock);
            std::thread::sleep(Duration::from_millis(700));
            let rec = self.rec.end()?;
            sm::close_overlay(self.pid, self.geo)?;
            let at =
                pressed.ok_or_else(|| format!("entrance {}: the key press was refused", i + 1))?;
            out.push(Series::new(&rec, &pattern, at));
        }
        Ok(out)
    }
}

/// One entrance's frames: time from the key (ms ticks), merged presents, the bar's and the
/// reference's share of the pattern.
struct Series {
    key: i64,
    frames: Vec<(i64, u32, f64, f64)>,
}

impl Series {
    fn new(rec: &Recording, pattern: &[f64], key: i64) -> Series {
        // Mean 0 is the bar's, the rest the reference's: each share is the strips' means
        // summed over the pattern's.
        let share = |f: &Frame, range: std::ops::Range<usize>| {
            let actual: f64 = f.means[range.clone()].iter().sum();
            let expected: f64 = pattern[range].iter().sum();
            actual / expected.max(1.0)
        };
        let n = pattern.len();
        let frames = rec
            .frames
            .iter()
            .filter(|f| f.means.len() == n)
            .map(|f| (f.qpc, f.accumulated, share(f, 0..1), share(f, 1..n)))
            .collect();
        Series { key, frames }
    }

    fn read(&self) -> Entrance {
        let bar: Vec<f64> = self.frames.iter().map(|f| f.2).collect();
        let refr: Vec<f64> = self.frames.iter().map(|f| f.3).collect();
        an::entrance(&bar, &refr, ENTRANCE_FRAMES)
    }
}

pub(crate) fn split(args: &Args) -> Result<bool, String> {
    if let Some((exe, pid)) = sys::find_core() {
        return Err(format!(
            "a {exe} runs (process {pid}): quit it first; this run never touches it"
        ));
    }
    let started = std::time::Instant::now();
    let ctx = Ctx::new(args)?;
    let snip = ctx.start_snip(args)?;
    let result = run_all(&ctx, snip);
    super::remove_scratch(&args.dir);
    let (mut text, passed) = result?;
    let _ = writeln!(text, "\nTook {:.0} s.", started.elapsed().as_secs_f64());
    print!("{text}");
    let out = args.out.clone().unwrap_or_else(|| {
        let stamp: String = sys::utc_now_iso().chars().filter(|c| *c != ':').collect();
        snip_e2e::results_dir().join(format!("split-{stamp}.md"))
    });
    sm::write_report(&out, &text)?;
    println!("written to {}", out.display());
    Ok(passed)
}

/// The settings of `cargo xtask smooth` in Rectangle mode, without the overlay's "Hold
/// Ctrl to look closer" hint, which its first three openings show near the selection.
fn write_settings(ctx: &Ctx, zones_light: &str) -> Result<(), String> {
    let text = format!(
        "{}\
         [shortcuts]\ntake_print_screen = false\ntake_record_key = false\n\
         [screenshots]\nmode = \"rectangle\"\nquick_markup = true\nauto_save = false\n\
         folder = '{}'\npreview_seconds = 4\nsound = false\nstart_tool = \"select\"\n\
         zones_light = \"{zones_light}\"\nmagnifier_hint_shown = 3\n",
        snip_e2e::TEST_GENERAL_SETTINGS,
        ctx.shots.display()
    );
    ctx.apply_settings(text)
}

fn run_all(ctx: &Ctx, snip: super::Proc) -> Result<(String, bool), String> {
    let header = sys::header();
    write_settings(ctx, "settled")?;
    let pattern = ctx.start_pattern(&["--windows"])?;
    let pid = snip.pid();
    let geo = Geo::new(ctx)?;
    let rec = Recorder::start()?;
    if rec.size != (geo.p.width(), geo.p.height()) {
        return Err(format!(
            "Desktop Duplication sees {:?}, the primary monitor is {}x{}",
            rec.size,
            geo.p.width(),
            geo.p.height()
        ));
    }
    let refresh = sys::refresh_ms(&ctx.clock);
    let run = Run {
        ctx,
        pid,
        geo: &geo,
        rec: &rec,
    };
    let plan = drags(ctx, &geo)?;
    let mut done = Vec::new();
    let mut errors = Vec::new();
    for d in &plan {
        sm::wait_idle(pid, false);
        eprintln!("harness: split {}", d.name);
        match run.drag(d) {
            Ok(r) => done.push((d, r)),
            Err(e) => errors.push(format!("drag {}: {e}", d.name)),
        }
        if let Err(e) = sm::close_overlay(pid, &geo) {
            errors.push(e);
            break;
        }
    }
    eprintln!("harness: split zones");
    sm::wait_idle(pid, false);
    let zones = write_settings(ctx, "always").and_then(|()| run.zones());
    let _ = sm::close_overlay(pid, &geo);
    sm::wait_idle(pid, false);
    write_settings(ctx, "settled")?;
    eprintln!("harness: split entrances");
    let entrances = run.entrances();
    let _ = sm::close_overlay(pid, &geo);
    drop(rec);
    ctx.stop_snip(snip);
    drop(pattern);

    let mut t = String::new();
    let _ = writeln!(t, "# Split probe (backlog 6)\n\n{header}");
    let px2 = geo.px(2.0).max(1);
    let _ = writeln!(
        t,
        "Primary monitor {}x{} at {} %, refresh {}; outline {} px, its dark edge {} px, a \
         zone line's appear distance {} px.\n",
        geo.p.width(),
        geo.p.height(),
        geo.scale,
        refresh.map_or("unknown".to_owned(), |r| format!("{r:.3} ms")),
        px2,
        geo.px(1.0).max(1),
        snip_render::appear_out_px(geo.scale)
    );
    for e in &errors {
        let _ = writeln!(t, "Error: {e}");
    }
    let split_pass =
        report_drags(&mut t, &ctx.clock, &done) && errors.is_empty() && done.len() == plan.len();
    match &zones {
        Ok((rec, rows)) => report_zones(&mut t, &ctx.clock, rec, *rows, &geo),
        Err(e) => {
            let _ = writeln!(t, "\n## Zones (not judged)\n\nError: {e}");
        }
    }
    let entrance_pass = match &entrances {
        Ok(series) => report_entrances(&mut t, &ctx.clock, series),
        Err(e) => {
            let _ = writeln!(t, "\n## Entrance\n\nError: {e}\n\nEntrance: FAIL (error)");
            false
        }
    };
    let passed = split_pass && entrance_pass;
    let _ = writeln!(t, "\n**Overall: {}**", if passed { "PASS" } else { "FAIL" });
    Ok((t, passed))
}

fn cell(t: &Tally) -> String {
    match t.worst {
        Some(w) if t.split > 0 => format!("**{}**/{} ({w:+})", t.split, t.read),
        _ => format!("{}/{}", t.split, t.read),
    }
}

/// The split check's tables; whether it passes.
fn report_drags(t: &mut String, clock: &sys::Qpc, done: &[(&Drag, DragDone)]) -> bool {
    let _ = writeln!(
        t,
        "## Split check\n\nPer group of moves: frames recorded (presents merged into them, \
         unseen), then per edge `split/read (worst gap)`: frames whose dim edge lay apart \
         from the outline / frames whose edge could be read. A gap is the dim's edge minus \
         the outline's, inward, in px: + the dim inside the outline, - undimmed pattern \
         outside it. Edges marked * move; the others stay as a control.\n"
    );
    let mut pass = true;
    let mut total = Tally::default();
    let mut moving_read = (0u32, 0u32);
    let mut details = Vec::new();
    for (d, r) in done {
        let names: Vec<String> = EDGE_NAMES
            .iter()
            .zip(d.moving)
            .map(|(n, m)| if m { format!("{n}*") } else { (*n).to_owned() })
            .collect();
        let _ = writeln!(
            t,
            "### {} (anchor {:?}, pointer x {:?}, y {:?}; rows {:?}, columns {:?})\n\n\
             | group | frames | {} |\n|---|---|---|---|---|---|",
            d.name,
            d.anchor,
            d.xs,
            d.ys,
            d.rows,
            d.cols,
            names.join(" | ")
        );
        for &(name, a, b) in &r.groups {
            let frames: Vec<&Frame> = r
                .rec
                .frames
                .iter()
                .filter(|f| f.qpc >= a && f.qpc < b)
                .collect();
            let merged: u32 = frames.iter().map(|f| f.accumulated.saturating_sub(1)).sum();
            let mut tallies = [Tally::default(); 4];
            for f in &frames {
                let gaps = frame_gaps(f, d.rows.len());
                for (k, g) in gaps.iter().enumerate() {
                    tallies[k].add(*g);
                    total.add(*g);
                    if let Some(g) = g
                        && *g != 0
                        && details.len() < 12
                    {
                        details.push(format!(
                            "{} {name}: {:.1} ms into the drag, {} edge gap {g:+} px; reads {}",
                            d.name,
                            clock.ms(r.groups[0].1, f.qpc),
                            EDGE_NAMES[k],
                            reads_text(f, d.rows.len(), k)
                        ));
                    }
                }
            }
            for (k, tal) in tallies.iter().enumerate() {
                if d.moving[k] {
                    moving_read.0 += tal.read;
                    moving_read.1 += tal.read + tal.unread;
                }
            }
            let _ = writeln!(
                t,
                "| {name} | {} (+{merged}) | {} |",
                frames.len(),
                tallies.iter().map(cell).collect::<Vec<_>>().join(" | ")
            );
        }
        let _ = writeln!(t);
    }
    if !details.is_empty() {
        let _ = writeln!(t, "Frames with a gap (first 12):\n");
        for d in &details {
            let _ = writeln!(t, "- {d}");
        }
        let _ = writeln!(t);
    }
    let share = f64::from(moving_read.0) / f64::from(moving_read.1.max(1));
    let verdict = if total.split > 0 {
        pass = false;
        "FAIL"
    } else if share < READ_SHARE || done.is_empty() {
        pass = false;
        "INCONCLUSIVE (too few frames read)"
    } else {
        "PASS"
    };
    let _ = writeln!(
        t,
        "Split check: {verdict}: {} split edge readings in {} read (worst {}); moving edges \
         read on {:.0} % of their frames.",
        total.split,
        total.read,
        total
            .worst
            .map_or("none".to_owned(), |w| format!("{w:+} px")),
        share * 100.0
    );
    pass
}

/// A frame's reads of edge `k` on each of its lines: `outline/dim` from that edge's end.
fn reads_text(f: &Frame, rows: usize, k: usize) -> String {
    let (r, c) = f.edges.split_at(rows.min(f.edges.len()));
    let lines = if k < 2 { r } else { c };
    lines
        .iter()
        .map(|e| {
            let e = e[k % 2];
            let n = |v: Option<u32>| v.map_or("-".to_owned(), |v| v.to_string());
            format!("{}/{}", n(e.outline), n(e.dim))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn report_zones(t: &mut String, clock: &sys::Qpc, rec: &Recording, rows: usize, geo: &Geo) {
    let appear = snip_render::appear_out_px(geo.scale).ceil() as i32;
    let (mut read, mut zero, mut closing, mut other) = (0, 0, 0, Vec::new());
    let origin = rec.frames.first().map_or(0, |f| f.qpc);
    for f in &rec.frames {
        let g = frame_gaps(f, rows);
        for (k, g) in g[..2].iter().enumerate() {
            let Some(g) = *g else { continue };
            read += 1;
            if g == 0 {
                zero += 1;
            } else if (1..=appear).contains(&g) {
                closing += 1;
            } else {
                other.push(format!(
                    "{:.1} ms, {} edge {g:+} px",
                    clock.ms(origin, f.qpc),
                    EDGE_NAMES[k]
                ));
            }
        }
    }
    let _ = writeln!(
        t,
        "\n## Zones (not judged)\n\n{} frames; {read} edge readings: {zero} at 0, {closing} \
         with the line up to its appear distance outside the light (closing in), {} other{}",
        rec.frames.len(),
        other.len(),
        if other.is_empty() { "." } else { ":" }
    );
    for o in other.iter().take(12) {
        let _ = writeln!(t, "- {o}");
    }
}

/// The entrance tables; whether no entrance was flagged.
fn report_entrances(t: &mut String, clock: &sys::Qpc, series: &[Series]) -> bool {
    let _ = writeln!(
        t,
        "\n## Entrance\n\n{} openings. Per opening: the frame (from the first recorded) where \
         the bar's region first changed and where the reference beside it did (the dim's \
         first step), and the frames flagged among the first {ENTRANCE_FRAMES} from the first \
         change: the bar over a reference still undimmed, the bar's region stepping back, \
         the dim stepping back.\n\n| # | frames | bar first | dim first | bar over undimmed | \
         bar back | dim back |\n|---|---|---|---|---|---|---|",
        series.len()
    );
    let mut flagged = Vec::new();
    for (i, s) in series.iter().enumerate() {
        let e = s.read();
        let o = |v: Option<usize>| v.map_or("-".to_owned(), |v| v.to_string());
        let l = |v: &[usize]| {
            if v.is_empty() {
                "-".to_owned()
            } else {
                format!("**{v:?}**")
            }
        };
        let _ = writeln!(
            t,
            "| {} | {} | {} | {} | {} | {} | {} |",
            i + 1,
            s.frames.len(),
            o(e.bar_first),
            o(e.ref_first),
            l(&e.over_undimmed),
            l(&e.bar_back),
            l(&e.ref_back)
        );
        if !e.clean() || e.bar_first.is_none() {
            flagged.push(i);
        }
    }
    // Every opening's frames from its first change, side by side by frame: the medians.
    let _ = writeln!(
        t,
        "\nMedian over the openings, by frame from the first change: ms from the key, bar, \
         reference (shares of the pattern).\n\n| frame | ms | bar | reference |\n|---|---|---|---|"
    );
    for k in 0..ENTRANCE_FRAMES {
        let at: Vec<(f64, f64, f64)> = series
            .iter()
            .filter_map(|s| {
                let e = s.read();
                let start = e.bar_first.into_iter().chain(e.ref_first).min()?;
                let f = s.frames.get(start + k)?;
                Some((clock.ms(s.key, f.0), f.2, f.3))
            })
            .collect();
        if at.is_empty() {
            break;
        }
        let med = |v: Vec<f64>| {
            let mut v = v;
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        let _ = writeln!(
            t,
            "| {k} | {:.1} | {:.3} | {:.3} |",
            med(at.iter().map(|a| a.0).collect()),
            med(at.iter().map(|a| a.1).collect()),
            med(at.iter().map(|a| a.2).collect())
        );
    }
    // The first opening, and up to three flagged ones, frame by frame.
    let mut shown: Vec<usize> = vec![0];
    shown.extend(flagged.iter().copied().filter(|&i| i != 0).take(3));
    for i in shown {
        let Some(s) = series.get(i) else { continue };
        let _ = writeln!(
            t,
            "\nOpening {}, frame by frame (ms from the key, presents merged, bar, reference):\n",
            i + 1
        );
        for (k, f) in s.frames.iter().take(ENTRANCE_FRAMES + 4).enumerate() {
            let _ = writeln!(
                t,
                "- {k}: {:.1} ms, x{}, {:.3}, {:.3}",
                clock.ms(s.key, f.0),
                f.1,
                f.2,
                f.3
            );
        }
    }
    let pass = flagged.is_empty() && !series.is_empty();
    let _ = writeln!(
        t,
        "\nEntrance: {}: {} of {} openings flagged{}.",
        if pass { "PASS" } else { "FAIL" },
        flagged.len(),
        series.len(),
        if flagged.is_empty() {
            String::new()
        } else {
            format!(
                " ({})",
                flagged
                    .iter()
                    .map(|i| (i + 1).to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    );
    pass
}
