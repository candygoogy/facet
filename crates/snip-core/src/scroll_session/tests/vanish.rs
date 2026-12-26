//! Pictures that float over a page and are gone in the next view.

use std::ops::Range;

use super::*;

const VW: usize = 48;
const VH: usize = 80;

struct Floating {
    id: u64,
    x: Range<usize>,
    y: Range<usize>,
    /// The positions at which it shows.
    shows: Range<usize>,
}

struct OnPage {
    id: u64,
    x: Range<usize>,
    y: Range<usize>,
    media: bool,
    repaints: bool,
}

struct Rolled {
    now: Rc<Cell<Instant>>,
    start: Instant,
    total: usize,
    limit: usize,
    body: Vec<u8>,
    floating: Vec<Floating>,
    on_page: Vec<OnPage>,
    /// Every scroll so far: when, from where and to where.
    scrolls: Vec<(Instant, usize, usize)>,
    notch: usize,
    glide: u64,
    /// While the window is late with its picture, and the place it shows then.
    stall: Option<(Range<Instant>, usize)>,
}

fn put(rows: &mut [u8], f: &Floating) {
    for y in f.y.clone() {
        for x in f.x.clone() {
            rows[(y * VW + x) * 4..][..4].copy_from_slice(&[
                200 + f.id as u8,
                x as u8,
                (y - f.y.start) as u8,
                255,
            ]);
        }
    }
}

impl Rolled {
    /// Page `seed` of the random test, drawn in the same order from the same numbers.
    fn new(seed: usize, glide: u64) -> Rolled {
        let mut state =
            0x9E37_79B9_7F4A_7C15_u64 ^ (seed as u64 + 1).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let mut rnd = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) as usize % n
        };
        for _ in 0..4 {
            rnd(1000);
        }
        let total = VH + 1 + rnd(200);
        let limit = if rnd(3) == 0 { VH + rnd(total) } else { 1000 };
        let floating = (0..rnd(3))
            .map(|i| {
                let (y, h) = (40 + rnd(32), 3 + rnd(8));
                let x = i * 30 + 4 + rnd(6);
                let from = if rnd(2) == 0 { 0 } else { rnd(total) };
                let to = if rnd(3) == 0 { rnd(total) + 20 } else { 9999 };
                Floating {
                    id: i as u64 + 1,
                    x: x..x + 8,
                    y: y..(y + h).min(VH),
                    shows: from..to,
                }
            })
            .collect();
        let on_page = (0..rnd(6))
            .map(|i| {
                let (y, h, x) = (rnd(total), 4 + rnd(70), rnd(20));
                OnPage {
                    id: 20 + i as u64,
                    x: x..x + 6 + rnd(20),
                    y: y..(y + h).min(total),
                    media: rnd(2) == 0,
                    repaints: rnd(2) == 0,
                }
            })
            .collect();
        let now = clock();
        Rolled {
            start: now.get(),
            now,
            total,
            limit,
            body: (0..VW * total)
                .flat_map(|i| (i as u32 * 37).to_le_bytes())
                .collect(),
            floating,
            on_page,
            scrolls: Vec::new(),
            notch: 48 + seed % 25,
            glide,
            stall: None,
        }
    }

    fn pass(&self, ms: u64) {
        self.now.set(self.now.get() + Duration::from_millis(ms));
    }

    /// Where the view is now, and how many scrolls have begun.
    fn place(&self) -> (usize, usize) {
        let now = self.now.get();
        let begun = self.scrolls.iter().take_while(|s| s.0 <= now).count();
        let Some((when, from, to)) = begun.checked_sub(1).map(|i| self.scrolls[i]) else {
            return (0, 0);
        };
        let (into, glide) = (now.duration_since(when).as_millis(), self.glide.into());
        let at = if into >= glide {
            to
        } else {
            (from as i64 + (to as i64 - from as i64) * into as i64 / glide as i64) as usize
        };
        (at, begun)
    }

    /// How many rows of the picture show anything but their own row of the page, and how
    /// many a part of something that floated over it.
    fn check(&self, rows: &[u8]) -> (usize, usize) {
        let (mut wrong, mut left) = (0, 0);
        for (row, own) in rows.chunks(VW * 4).zip(self.body.chunks(VW * 4)) {
            let pixels = row.as_chunks::<4>().0.iter().zip(own.as_chunks::<4>().0);
            let mut differ = pixels.filter(|(a, b)| a != b).map(|(a, b)| {
                // A box that repaints changes the first byte of one pixel.
                let floats = a[3] == 255 && (201..=202).contains(&a[0]);
                (floats, floats || a[1..] == b[1..])
            });
            let all: Vec<_> = differ.by_ref().collect();
            wrong += usize::from(all.iter().any(|d| !d.1));
            left += usize::from(all.iter().any(|d| d.0));
        }
        (wrong, left)
    }
}

impl Page for Rolled {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        self.pass(3);
        let at = self.place().0;
        let crop = self.crop();
        let part = |id, x: &Range<usize>, top: i32, bottom: i32, media| {
            snip_capture::scroll_report::ReportPart {
                id,
                rect: Rect {
                    left: crop.left + x.start as i32,
                    right: crop.left + x.end as i32,
                    top: crop.top + top,
                    bottom: crop.top + bottom,
                },
                media,
                control: 0,
            }
        };
        let own = self.on_page.iter().map(|p| {
            let (top, bottom) = (p.y.start as i32, p.y.end as i32);
            part(p.id, &p.x, top - at as i32, bottom - at as i32, p.media)
        });
        let over = self.floating.iter().filter(|f| f.shows.contains(&at));
        let over = over.map(|f| part(f.id, &f.x, f.y.start as i32, f.y.end as i32, true));
        Ok(ScrollReport {
            owner: 1,
            rect: crop,
            percent: at as f64 / (self.total - VH) as f64 * 100.0,
            view: VH as f64 / self.total as f64 * 100.0,
            parts: own
                .chain(over)
                .filter(|p| p.rect.intersect(&crop).is_some())
                .collect(),
            truncated: false,
        })
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        self.pass(8);
        let (mut at, stop) = self.place();
        if let Some((_, stands)) = self
            .stall
            .as_ref()
            .filter(|s| s.0.contains(&self.now.get()))
        {
            at = *stands;
        }
        let mut frame = self.body[at * VW * 4..][..VH * VW * 4].to_vec();
        for p in self.on_page.iter().filter(|p| !p.media && p.repaints) {
            let (top, bottom) = (p.y.start as i32 - at as i32, p.y.end as i32 - at as i32);
            if top < 0 && bottom > 3 {
                let px = (bottom as usize - 3).min(VH - 1) * VW * 4 + p.x.start * 4 + 8;
                frame[px] = frame[px].wrapping_add((stop as u8).wrapping_add(1));
            }
        }
        for f in self.floating.iter().filter(|f| f.shows.contains(&at)) {
            put(&mut frame, f);
        }
        Some(frame)
    }

    fn crop(&self) -> Rect {
        Rect {
            left: 100,
            top: 200,
            right: 100 + VW as i32,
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
        let at = self.place().0;
        let to = at as i64 + i64::from(notches) * self.notch as i64;
        let to = to.clamp(0, (self.total - VH) as i64) as usize;
        self.scrolls.push((self.now.get(), at, to));
        Ok(())
    }

    fn covered(&mut self) -> bool {
        false
    }
}

struct Rolling {
    end: End,
    rows: usize,
    wrong: usize,
    left: usize,
    lost: bool,
    scrolls: usize,
    floats: bool,
}

fn roll(seed: usize, glide: u64) -> Rolling {
    let mut page = Rolled::new(seed, glide);
    let done = Duration::from_millis(glide + 700) * 200;
    let mut clock = Fixed {
        now: Rc::clone(&page.now),
        script: vec![(page.start + done, Control::Done)],
    };
    let (_tx, rx) = channel();
    let options = Options {
        max_height: page.limit as u32,
    };
    let outcome = run(&mut page, &mut clock, &rx, options, &mut |_| {});
    let rows = outcome.picture.expect("a picture").bgra;
    let count = rows.len() / (VW * 4);
    let lost = matches!(outcome.end, End::Early(_));
    let (wrong, left) = page.check(&rows);
    Rolling {
        end: outcome.end,
        rows: count,
        wrong,
        left,
        lost,
        scrolls: page.scrolls.len(),
        floats: !page.floating.is_empty(),
    }
}

/// A floating picture showed only once before a notch took its place out of view.
const SEEN_ONCE_BY_AUTO: [usize; 6] = [13, 61, 120, 339, 544, 984];

/// Whatever floats over a page, however far each scroll goes: the run gets to the end, and
/// every row is the page's own but for what floated there.
#[test]
fn what_floats_over_a_page_never_costs_a_row_of_it() {
    for glide in [0, 150] {
        for seed in SEEN_ONCE_BY_AUTO {
            let page = roll(seed, glide);
            assert_eq!(
                (page.wrong, page.lost),
                (0, false),
                "page {seed}, glide {glide}"
            );
        }
    }
}

/// The PC is busy: for over a second the window shows the place two rows after the last one,
/// while the page reports that it has moved on, to its end.
#[test]
fn a_window_that_is_late_with_its_picture_costs_no_rows() {
    let mut page = Rolled::new(0, 0);
    page.floating.clear();
    page.on_page.clear();
    page.limit = 1000;
    let ms = Duration::from_millis;
    page.stall = Some((page.start + ms(300)..page.start + ms(1500), 2));
    let mut clock = Fixed {
        now: Rc::clone(&page.now),
        script: Vec::new(),
    };
    let (_tx, rx) = channel();
    let options = Options { max_height: 1000 };
    let outcome = run(&mut page, &mut clock, &rx, options, &mut |_| {});
    assert_eq!(outcome.end, End::Bottom);
    assert!(outcome.picture.expect("a picture").bgra == page.body);
}

/// All 30,000 pages, for a change to the joining (`VANISH_GLIDE`,
/// `VANISH_COUNT`, `VANISH_OUT` for a line per page). Prints; asserts only that no row is
/// wrong. With `VANISH_GLIDE=0` the page jumps: nothing on the way shows what floats, and
/// on some pages it stays.
#[test]
#[ignore = "a minute of work: 30,000 random pages"]
fn random_pages_with_floating_pictures() {
    let var = |name: &str| std::env::var(name).ok();
    let number = |name: &str, or| var(name).and_then(|v| v.parse().ok()).unwrap_or(or);
    let count = number("VANISH_COUNT", 30_000);
    let glide = number("VANISH_GLIDE", 150) as u64;
    let mut all: Vec<(usize, Rolling)> = std::thread::scope(|scope| {
        let part = |t| move || (t..count).step_by(4).map(|s| (s, roll(s, glide))).collect();
        let parts: Vec<_> = (0..4)
            .map(|t| scope.spawn::<_, Vec<(usize, Rolling)>>(part(t)))
            .collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    all.sort_by_key(|(seed, _)| *seed);
    let tally = |f: &dyn Fn(&Rolling) -> bool| all.iter().filter(|(_, r)| f(r)).count();
    let wrong: Vec<usize> = all.iter().filter(|r| r.1.wrong > 0).map(|r| r.0).collect();
    println!(
        "glide {glide}: {count} pages; wrong {} ({} rows); something floating left in {}; lost {}, of them without a floating \
         picture {}; limit {}; most scrolls {}; wrong: {wrong:?}",
        wrong.len(),
        all.iter().map(|r| r.1.wrong).sum::<usize>(),
        tally(&|r| r.left > 0),
        tally(&|r| r.lost),
        tally(&|r| r.lost && !r.floats),
        tally(&|r| r.end == End::Limit),
        all.iter().map(|r| r.1.scrolls).max().unwrap_or(0),
    );
    if let Some(out) = var("VANISH_OUT") {
        let lines: String = all
            .iter()
            .map(|(s, r)| {
                format!(
                    "{s} {:?} {} {} {} {}\n",
                    r.end, r.rows, r.lost, r.wrong, r.scrolls
                )
            })
            .collect();
        std::fs::write(out, lines).unwrap();
    }
    assert!(wrong.is_empty());
}
