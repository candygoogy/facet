//! What a run on a real page saw, kept for looking at afterwards: every capture with its
//! report, every frame that differs from the one before, every push with its guide and the
//! stitcher's answer, every move. Written as the run goes (a run's frames are too many to
//! hold), so a run that ends early leaves the evidence for why. Tests only.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use snip_stitch::{Guide, Part, Step, Stitcher};

use super::Sample;

struct Trace {
    dir: PathBuf,
    began: Instant,
    /// What the page says of its own position.
    page: Box<dyn Fn() -> Option<i64>>,
    last: Vec<u8>,
    frames: usize,
    lines: String,
}

thread_local! {
    static TRACE: RefCell<Option<Trace>> = const { RefCell::new(None) };
}

/// Keeps what the run on this thread sees in `dir`, a new folder.
pub(super) fn start(dir: &Path, page: impl Fn() -> Option<i64> + 'static) {
    std::fs::create_dir_all(dir).expect("the trace's folder");
    TRACE.set(Some(Trace {
        dir: dir.to_path_buf(),
        began: Instant::now(),
        page: Box::new(page),
        last: Vec::new(),
        frames: 0,
        lines: String::new(),
    }));
}

/// Ends the trace: kept when `keep`, else its folder goes.
pub(super) fn finish(keep: bool) {
    let Some(trace) = TRACE.take() else { return };
    if keep {
        std::fs::write(trace.dir.join("trace.txt"), trace.lines).expect("the trace written");
        println!("trace kept: {}", trace.dir.display());
    } else {
        std::fs::remove_dir_all(&trace.dir).expect("the trace's own folder removed");
    }
}

fn with(note: impl FnOnce(&mut Trace, u128)) {
    TRACE.with_borrow_mut(|trace| {
        if let Some(trace) = trace {
            let at = trace.began.elapsed().as_millis();
            note(trace, at);
        }
    });
}

pub(super) fn seen(sample: &Sample, stable: bool, still: bool) {
    with(|t, at| {
        if t.last != sample.frame {
            t.frames += 1;
            let _ = std::fs::write(t.dir.join(format!("{:03}.raw", t.frames)), &sample.frame);
            t.last.clone_from(&sample.frame);
        }
        let page = (t.page)();
        let _ = writeln!(
            t.lines,
            "seen {at} position {} extent {} stable {stable} still {still} frame {} page {page:?}",
            sample.position, sample.extent, t.frames
        );
    });
}

pub(super) fn pushed(guide: Option<&Guide>, step: Step, offered: bool) {
    with(|t, at| {
        let _ = write!(
            t.lines,
            "push {at} frame {} offered {offered} step {step:?}",
            t.frames
        );
        if let Some(g) = guide {
            let _ = write!(
                t.lines,
                " position {} extent {} parts",
                g.position, g.extent
            );
            for p in &g.parts {
                let _ = write!(
                    t.lines,
                    " {:x}:{}:{}:{}:{}:{}",
                    p.id, p.x.start, p.x.end, p.y.start, p.y.end, p.media
                );
            }
        }
        t.lines.push('\n');
    });
}

pub(super) fn moved(what: &str) {
    with(|t, at| {
        let _ = writeln!(t.lines, "move {at} {what}");
    });
}

/// The guide of a `push` line, as [`pushed`] wrote it.
fn guide_of(line: &str) -> Guide {
    let after = |name: &str| line.split(name).nth(1).expect(name);
    let number = |name: &str| after(name).split(' ').next().unwrap().parse().unwrap();
    Guide {
        position: number(" position "),
        extent: number(" extent "),
        parts: after(" parts")
            .split_whitespace()
            .map(|part| {
                let f: Vec<&str> = part.split(':').collect();
                let n = |i: usize| f[i].parse::<i32>().unwrap();
                Part {
                    id: u64::from_str_radix(f[0], 16).unwrap(),
                    x: n(1)..n(2),
                    y: n(3)..n(4),
                    media: f[5] == "true",
                }
            })
            .collect(),
    }
}

/// Gives the frames and guides of a kept run (`SCROLL_REPLAY`: its folder) to the stitcher
/// again and prints each answer beside the one in the run. `SCROLL_REPLAY_WITHOUT=<n>`
/// leaves frame `n` out, to see whether that one frame made the difference.
#[test]
#[ignore = "needs a kept run: SCROLL_REPLAY=<folder>"]
fn a_kept_run_is_given_to_the_stitcher_again() {
    let dir = std::path::PathBuf::from(std::env::var("SCROLL_REPLAY").expect("SCROLL_REPLAY"));
    let without = std::env::var("SCROLL_REPLAY_WITHOUT").ok();
    let trace = std::fs::read_to_string(dir.join("trace.txt")).expect("the trace");
    // The page the traces are kept for: 1247 x 816 at 100 %, wider pages by their size.
    let width: usize = std::env::var("SCROLL_REPLAY_WIDTH").map_or(1247, |w| w.parse().unwrap());
    let mut stitcher: Option<Stitcher> = None;
    for line in trace
        .lines()
        .filter(|l| l.starts_with("push ") && l.contains(" offered true ") && l.contains(" parts"))
    {
        let word = |i: usize| line.split(' ').nth(i).unwrap();
        let (frame, then) = (word(3), line.split(" step ").nth(1).unwrap());
        let then = then.split(' ').next().unwrap();
        if without.as_deref() == Some(frame) {
            println!("frame {frame}: left out (in the run {then})");
            continue;
        }
        let n: usize = frame.parse().unwrap();
        let pixels = std::fs::read(dir.join(format!("{n:03}.raw"))).expect("the frame");
        let guide = guide_of(line);
        let position = guide.position;
        let height = pixels.len() / 4 / width;
        let stitcher =
            stitcher.get_or_insert_with(|| Stitcher::new(width, height, 60_000).unwrap());
        // The run waited: its next push says how that went.
        if then.starts_with("Accepted") {
            stitcher.stood(snip_stitch::Stood::Long);
        }
        let step = stitcher.push(&pixels, Some(guide));
        println!("frame {frame} at {position}: {step:?} (in the run {then})");
        if !matches!(step, Step::Accepted(_) | Step::Lost | Step::Wait) {
            break;
        }
    }
    let (rows, cut) = stitcher.expect("a push in the trace").finish_with_cut();
    println!("{} rows, {cut} held back", rows.len());
}
