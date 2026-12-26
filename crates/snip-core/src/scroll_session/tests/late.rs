//! Random pages whose rows look alike (cards, number tables, code), some see-through or with
//! gaps over a background that repeats and stands still, on a PC that is busy: the window is
//! behind the page's report for a while, or the report behind the window.

use std::ops::Range;
use std::sync::OnceLock;

use super::*;

const VH: usize = 120;
/// The view's width: 64, or another multiple of it with `LATE_W`.
fn vw() -> usize {
    static WIDTH: OnceLock<usize> = OnceLock::new();
    let set = || std::env::var("LATE_W").ok()?.parse().ok();
    *WIDTH.get_or_init(|| set().unwrap_or(64))
}

/// The background's own period, both ways.
const TILE: usize = 40;

/// How much of a page's pixel is its own: all, most (paper one sees through), nothing.
const SOLID: u8 = 255;
const GLASS: u8 = 128;
const HOLE: u8 = 0;

struct Random(u64);

impl Random {
    fn new(seed: usize) -> Random {
        let mut r =
            Random(0x9E37_79B9_7F4A_7C15 ^ (seed as u64 + 1).wrapping_mul(0x94D0_49BB_1331_11EB));
        for _ in 0..4 {
            r.below(9);
        }
        r
    }

    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }
}

/// The page's own pixels.
struct Sheet {
    rows: Vec<u8>,
    paper: u8,
}

impl Sheet {
    fn grow(&mut self, rows: usize, with: u8) {
        for _ in 0..rows * vw() {
            self.rows.extend([240, 240, 240, with]);
        }
    }

    /// A character, 6 by 8, at a place counted from the page's top, and others like it in
    /// every other 64 columns.
    fn put(&mut self, char: usize, x: usize, y: usize) {
        for k in 0..vw() / 64 {
            self.one(char + k * 1000, x + k * 64, y);
        }
    }

    fn one(&mut self, char: usize, x: usize, y: usize) {
        let ink = (char as u64 + 1)
            .wrapping_mul(0xD6E8_FEB8_6659_FD93)
            .rotate_left(17);
        for i in (0..48).filter(|i| ink >> i & 1 == 1) {
            let at = ((y + i / 6) * vw() + x + i % 6) * 4;
            if let Some(px) = self.rows.get_mut(at..at + 4).filter(|_| x + i % 6 < vw()) {
                px[..3].fill(30);
            }
        }
    }

    /// Rows of their own, as a heading or a picture is.
    fn block(&mut self, rows: usize, r: &mut Random) {
        let top = self.rows.len() / (vw() * 4);
        self.grow(rows, SOLID);
        for i in top * vw()..(top + rows) * vw() {
            let c = r.below(200) as u8;
            self.rows[i * 4..i * 4 + 3].fill(c);
        }
    }

    fn new(seed: usize) -> (Sheet, bool) {
        let mut r = Random::new(seed);
        let backdrop = r.below(2) == 0;
        let paper = if backdrop && r.below(2) == 0 {
            GLASS
        } else {
            SOLID
        };
        let gap = if backdrop { HOLE } else { SOLID };
        let mut sheet = Sheet {
            rows: Vec::new(),
            paper,
        };
        let (kind, tall) = (r.below(3), 24 + r.below(50));
        // How many of the cards are like no other.
        let own = [0, 1, 3, 8][r.below(4)];
        let count = 6 + r.below(24);
        for i in 0..count {
            let top = sheet.rows.len() / (vw() * 4);
            if r.below(12) == 0 {
                let rows = 6 + r.below(40);
                sheet.block(rows, &mut r);
            } else if r.below(25) == 0 {
                sheet.grow(60 + r.below(200), SOLID);
            } else if kind == 0 {
                sheet.grow(tall, sheet.paper);
                sheet.grow(6, gap);
                (0..6).for_each(|k| sheet.put(k, 6 + k * 7, top + 5));
                if r.below(8) < own {
                    (0..6).for_each(|k| sheet.put(100 + i * 6 + k, 6 + k * 7, top + 15));
                }
            } else {
                let lines = 3 + r.below(6);
                for line in 0..lines {
                    let y = top + line * 12;
                    sheet.grow(12, sheet.paper);
                    if kind == 1 {
                        (0..3).for_each(|k| sheet.put(k, 4 + k * 7, y + 2));
                        (4..8).for_each(|k| sheet.put(10 + r.below(10), 4 + k * 7, y + 2));
                    } else if r.below(4) > 0 {
                        let (indent, word) = (r.below(3) * 2, r.below(6) * 5);
                        (0..5).for_each(|k| sheet.put(20 + word + k, 4 + (indent + k) * 7, y + 2));
                    }
                }
                sheet.grow(5, gap);
            }
        }
        // A foot: something of its own, or nothing at all.
        let foot = VH / 2 + r.below(VH);
        if r.below(3) > 0 {
            sheet.block(foot, &mut r);
        } else {
            sheet.grow(foot, SOLID);
        }
        (sheet, backdrop)
    }

    fn total(&self) -> usize {
        self.rows.len() / (vw() * 4)
    }
}

/// What stands still behind the page at a place of the view.
fn behind(i: usize) -> u8 {
    let (x, y) = (i % vw() % TILE, i / vw() % TILE);
    ((x * 7 + y * 13 + x * y) % 250) as u8
}

/// Who is behind for a while: the window with its picture, or the report.
#[derive(Clone, Copy, PartialEq)]
enum Behind {
    Window,
    Report,
}

struct Late {
    now: Rc<Cell<Instant>>,
    sheet: Sheet,
    backdrop: bool,
    /// Where the page came from and goes to, and when.
    glide: (Instant, usize, usize),
    /// While one of the two shows an earlier moment, and that moment.
    stall: Option<(Range<Instant>, Behind)>,
    notch: usize,
    random: Random,
    /// By hand: when the user scrolls next, whether the place is lost, and when all is done.
    user: Option<Instant>,
    lost: Rc<Cell<bool>>,
    done: Rc<Cell<bool>>,
    turns: usize,
    /// The hand pressed Done before the page's end: it had scrolled often enough.
    stops: Rc<Cell<bool>>,
    /// Where the window shows the page: for a kept trace.
    shows: Rc<Cell<usize>>,
}

const GLIDE: u64 = 150;

impl Late {
    fn at(&self, when: Instant) -> usize {
        let (began, from, to) = self.glide;
        let into = when
            .saturating_duration_since(began)
            .as_millis()
            .min(GLIDE.into()) as i64;
        (from as i64 + (to as i64 - from as i64) * into / GLIDE as i64) as usize
    }

    fn seen_by(&self, who: Behind) -> usize {
        let now = self.now.get();
        let stall = self
            .stall
            .as_ref()
            .filter(|s| s.1 == who && s.0.contains(&now));
        self.at(stall.map_or(now, |s| s.0.start))
    }

    fn go(&mut self, by: i64) {
        let now = self.now.get();
        // What is behind stays at what it shows until it has caught up.
        let from = self.at(now);
        let to = (from as i64 + by).clamp(0, (self.sheet.total() - VH) as i64) as usize;
        self.glide = (now, from, to);
        if self.random.below(3) == 0 {
            let ms = |n: usize| Duration::from_millis(n as u64);
            let start = now + ms(self.random.below(GLIDE as usize + 30));
            let end = start + ms(100 + self.random.below(1400));
            let who = if self.random.below(4) == 0 {
                Behind::Report
            } else {
                Behind::Window
            };
            self.stall = Some((start..end, who));
        }
    }

    fn pass(&mut self, ms: u64) {
        let now = self.now.get() + Duration::from_millis(ms);
        self.now.set(now);
        if self.user.is_some_and(|at| at <= now) {
            self.turns += 1;
            let at = self.at(now);
            if self.lost.get() && self.turns < 400 {
                self.go(-(self.notch as i64));
            } else if at + VH < self.sheet.total() && self.turns < 400 {
                let by = self.notch * (1 + self.random.below(2));
                self.go(by.min(VH * 3 / 4) as i64);
            } else {
                self.stops.set(at + VH < self.sheet.total());
                self.done.set(true);
            }
            let rest = GLIDE as usize + 700 + self.random.below(900);
            // At the end the user looks at the picture before pressing Done.
            let rest = if self.at(now + Duration::from_secs(1)) + VH == self.sheet.total() {
                3000
            } else {
                rest
            };
            self.user = Some(now + Duration::from_millis(rest as u64));
        }
    }

    fn wrong(&self, picture: &[u8]) -> Vec<usize> {
        let own = self.sheet.rows.chunks(vw() * 4);
        let differs = |(a, b): (&[u8; 4], &[u8; 4])| match b[3] {
            SOLID => a[..3] != b[..3],
            GLASS => !(b[0] - b[0] / 8..=b[0] - b[0] / 8 + 31).contains(&a[0]),
            _ => false,
        };
        let rows = picture.chunks(vw() * 4).zip(own).enumerate();
        rows.filter(|(_, (a, b))| {
            a.as_chunks::<4>()
                .0
                .iter()
                .zip(b.as_chunks::<4>().0)
                .any(differs)
        })
        .map(|(row, _)| row)
        .collect()
    }
}

impl Page for Late {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        self.pass(3);
        let (at, total) = (self.seen_by(Behind::Report), self.sheet.total());
        Ok(ScrollReport {
            owner: 1,
            rect: self.crop(),
            percent: at as f64 / (total - VH) as f64 * 100.0,
            view: VH as f64 / total as f64 * 100.0,
            parts: Vec::new(),
            truncated: false,
        })
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        self.pass(20);
        let at = self.seen_by(Behind::Window);
        self.shows.set(at);
        let mut frame = self.sheet.rows[at * vw() * 4..][..VH * vw() * 4].to_vec();
        for (i, px) in frame.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let back = if self.backdrop { behind(i) } else { 0 };
            let shade = match px[3] {
                SOLID => px[0],
                GLASS => px[0] - px[0] / 8 + back / 8,
                _ => back,
            };
            *px = [shade, shade, shade, 255];
        }
        Some(frame)
    }

    fn crop(&self) -> Rect {
        Rect {
            left: 100,
            top: 200,
            right: 100 + vw() as i32,
            bottom: 200 + VH as i32,
        }
    }

    fn routes(&mut self) -> Routes {
        Routes {
            percent: Percent::NotTimed,
            wheel_message: true,
            wheel_input: false,
        }
    }

    fn scroll(&mut self, _: &ScrollReport, plan: Plan) -> Result<(), MoveError> {
        let Plan::Wheel(notches) = plan else {
            unreachable!("only the wheel moves this page")
        };
        self.go(i64::from(notches) * self.notch as i64);
        Ok(())
    }

    fn covered(&mut self) -> bool {
        false
    }
}

pub(super) struct Time {
    pub(super) now: Rc<Cell<Instant>>,
    pub(super) done: Rc<Cell<bool>>,
    /// Somebody presses Done at last on a run that would never end.
    pub(super) until: Instant,
    /// The bar goes away with Done, and whether it has.
    pub(super) closes: bool,
    pub(super) closed: bool,
}

impl Clock for Time {
    fn now(&self) -> Instant {
        self.now.get()
    }

    fn wait(&mut self, d: Duration, _: &Receiver<Control>) -> Option<Control> {
        self.now.set(self.now.get() + d);
        if self.closed {
            return Some(Control::Cancel);
        }
        let done = self.done.take() || self.now.get() > self.until;
        self.closed = self.closes && done;
        done.then_some(Control::Done)
    }
}

struct Ending {
    end: End,
    wrong: Vec<usize>,
    /// Rows of the page below the picture's end.
    missing: usize,
    lost: usize,
    /// The user knows: it ended early, the message to scroll back still stands, or they
    /// pressed Done before the page's end themselves.
    told: bool,
    /// A line at the end says that something is wrong with the picture.
    said: bool,
    took: Duration,
}

fn scrolled(seed: usize, auto: bool, keep: Option<&std::path::Path>) -> Ending {
    ran(seed, auto, false, keep)
}

fn ran(seed: usize, auto: bool, closes: bool, keep: Option<&std::path::Path>) -> Ending {
    let (sheet, backdrop) = Sheet::new(seed);
    let now = clock();
    let start = now.get();
    let mut random = Random::new(seed + 1_000_000);
    let stops = Rc::new(Cell::new(false));
    let (lost, done) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
    let mut page = Late {
        now: Rc::clone(&now),
        sheet,
        backdrop,
        glide: (start, 0, 0),
        stall: None,
        notch: 25 + random.below(35),
        random,
        user: (!auto).then_some(start + Duration::from_millis(900)),
        lost: Rc::clone(&lost),
        done: Rc::clone(&done),
        turns: 0,
        stops: Rc::clone(&stops),
        shows: Rc::default(),
    };
    let until = start + Duration::from_secs(900);
    let mut clock = Time {
        now,
        done,
        until,
        closes,
        closed: false,
    };
    let (_tx, rx) = channel();
    let options = Options {
        auto,
        max_height: 100_000,
    };
    let mut times = 0;
    if let Some(dir) = keep {
        let shows = Rc::clone(&page.shows);
        trace::start(dir, move || Some(shows.get() as i64));
    }
    let outcome = run(&mut page, &mut clock, &rx, options, &mut |e| {
        if let ScrollEvent::Progress { mode, .. } = e {
            let waits = mode == Mode::Waiting;
            times += usize::from(waits && !lost.replace(waits));
            lost.set(waits);
        }
    });
    trace::finish(keep.is_some());
    let told = matches!(outcome.end, End::Early(_)) || lost.get() || stops.get();
    let said = matches!(outcome.end, End::Early(_)) || outcome.says.is_some();
    let picture = outcome.picture.expect("a picture").bgra;
    Ending {
        end: outcome.end,
        wrong: page.wrong(&picture),
        missing: page
            .sheet
            .total()
            .saturating_sub(picture.len() / (vw() * 4)),
        lost: times,
        told,
        said,
        took: clock.now().duration_since(start),
    }
}

/// Never a wrong row, and Facet's own run ends at the page's end or says why not.
#[test]
fn a_busy_pc_never_puts_a_row_in_a_wrong_place() {
    for seed in 0..150 {
        for auto in [true, false] {
            let ran = scrolled(seed, auto, None);
            assert_eq!(ran.wrong.len(), 0, "page {seed}, auto {auto}");
            // A window that stops a pixel or two before the end shows that much less.
            assert!(
                ran.missing <= 2 || ran.told,
                "page {seed}, auto {auto}: {:?}, {} short",
                ran.end,
                ran.missing
            );
        }
    }
}

/// Done while the last rows are in doubt looks at them once more. The bar may be gone by then:
/// that throws no picture away.
#[test]
fn a_bar_that_goes_with_done_takes_no_picture_along() {
    for seed in 0..40 {
        let ran = ran(seed, false, true, None);
        assert_eq!(ran.end, End::Done, "page {seed}");
        assert_eq!(ran.wrong.len(), 0, "page {seed}");
    }
}

/// Many more of them, for a change to the joining (`LATE_COUNT`, `LATE_AUTO`, `LATE_W`).
#[test]
#[ignore = "a minute of work: 30,000 random pages"]
fn random_pages_on_a_busy_pc() {
    let number = |name: &str, or| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(or)
    };
    let (count, auto) = (number("LATE_COUNT", 30_000), number("LATE_AUTO", 1) == 1);
    if let Ok(seed) = std::env::var("LATE_KEEP") {
        let dir = std::path::PathBuf::from(std::env::var("LATE_DIR").expect("LATE_DIR"));
        let ran = scrolled(seed.parse().unwrap(), auto, Some(&dir));
        println!(
            "auto {auto}: {:?}, wrong {} {:?}, missing {}, lost {}",
            ran.end,
            ran.wrong.len(),
            ran.wrong,
            ran.missing,
            ran.lost
        );
        return;
    }
    let all: Vec<(usize, Ending)> = std::thread::scope(|scope| {
        let part = |t| {
            move || {
                (t..count)
                    .step_by(4)
                    .map(|s| (s, scrolled(s, auto, None)))
                    .collect()
            }
        };
        let parts: Vec<_> = (0..4)
            .map(|t| scope.spawn::<_, Vec<(usize, Ending)>>(part(t)))
            .collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    let which = |f: &dyn Fn(&Ending) -> bool| {
        let mut seeds: Vec<usize> = all.iter().filter(|(_, r)| f(r)).map(|r| r.0).collect();
        seeds.sort_unstable();
        (seeds.len(), seeds.into_iter().take(12).collect::<Vec<_>>())
    };
    println!(
        "auto {auto}, {count} pages: wrong {:?}, without a word {:?}; right but in doubt {:?}; short {:?}; short without a word {:?}; lost on the way {:?}; mean time {:?}",
        which(&|r| !r.wrong.is_empty()),
        which(&|r| !r.wrong.is_empty() && !r.said),
        which(&|r| r.wrong.is_empty() && r.missing <= 2 && r.said),
        which(&|r| r.missing > 2),
        which(&|r| r.missing > 2 && !r.told),
        which(&|r| r.lost > 0),
        all.iter().map(|r| r.1.took).sum::<Duration>() / count as u32,
    );
    assert_eq!(which(&|r| !r.wrong.is_empty() && !r.said).0, 0);
}
