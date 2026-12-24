//! Pictures that float over a page and are gone in the next view, scrolled by hand: the
//! stitcher's random pages (`random30k`, r1222), run through the session with everything it
//! has while the user scrolls: every report and frame it takes on the way included.

use std::ops::Range;

use super::*;

const VW: usize = 48;
const VH: usize = 80;
/// The view rests this long at every stop: long enough to be joined.
const REST: u64 = 700;

/// How the page gets from one stop to the next.
#[derive(Clone, Copy, Debug)]
struct Hand {
    /// Facet scrolls, by notches of more than half a view; else the user, from stop to stop.
    auto: bool,
    /// The time a scroll takes; 0 jumps.
    glide: u64,
}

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
    /// Every scroll so far or to come: when, from where and to where.
    scrolls: Vec<(Instant, usize, usize)>,
    notch: usize,
    hand: Hand,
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
    fn new(seed: usize, hand: Hand) -> Rolled {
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
        let mut scrolls = Vec::new();
        let (mut at, mut when) = (0, now.get());
        while !hand.auto && at + VH < total {
            let to = (at + 1 + rnd(55)).min(total - VH);
            when += Duration::from_millis(REST);
            scrolls.push((when, at, to));
            when += Duration::from_millis(hand.glide);
            at = to;
        }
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
            scrolls,
            notch: 48 + seed % 25,
            hand,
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
        let (into, glide) = (now.duration_since(when).as_millis(), self.hand.glide.into());
        let at = if into >= glide {
            to
        } else {
            (from as i64 + (to as i64 - from as i64) * into as i64 / glide as i64) as usize
        };
        (at, begun)
    }

    /// The page with what floats over it at `at`: what a picture ending there shows.
    fn truth(&self, at: usize) -> Vec<u8> {
        let mut rows = self.body.clone();
        for f in self.floating.iter().filter(|f| f.shows.contains(&at)) {
            put(&mut rows[at * VW * 4..], f);
        }
        rows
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
        let (at, stop) = self.place();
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
    lost: bool,
    scrolls: usize,
    floats: bool,
}

fn roll(seed: usize, hand: Hand) -> Rolling {
    let mut page = Rolled::new(seed, hand);
    let rest = Duration::from_millis(hand.glide + REST);
    // By hand the user presses Done at the page's end. Facet's own run ends by itself.
    let done = page
        .scrolls
        .last()
        .map_or(rest * 200, |s| s.0 + rest - page.start);
    let mut clock = Fixed {
        now: Rc::clone(&page.now),
        script: vec![(page.start + done, Control::Done)],
    };
    let (_tx, rx) = channel();
    let (mut height, mut lost) = (0, false);
    let options = Options {
        auto: hand.auto,
        max_height: page.limit as u32,
    };
    let outcome = run(&mut page, &mut clock, &rx, options, &mut |e| match e {
        ScrollEvent::Progress { height: h, .. } => height = h as usize,
        ScrollEvent::Say(line) => lost |= line == HAND_LOST,
        _ => {}
    });
    let rows = outcome.picture.expect("a picture").bgra;
    let count = rows.len() / (VW * 4);
    lost |= matches!(outcome.end, End::Early(_));
    // The last view taken may show what floats over it. A run the maximum height ended took
    // the view it ended on as well when that is what filled it up, else perhaps not.
    let mut views = vec![height.saturating_sub(VH)];
    if outcome.end == End::Limit {
        views.push(page.place().0);
        if count > height {
            views.remove(0);
        }
    }
    let wrong = views.iter().map(|at| {
        let truth = page.truth(*at);
        rows.chunks(VW * 4)
            .zip(truth.chunks(VW * 4))
            .filter(|(a, b)| a != b)
            .count()
    });
    Rolling {
        end: outcome.end,
        rows: count,
        wrong: wrong.min().unwrap_or(0),
        lost,
        scrolls: page.scrolls.len(),
        floats: !page.floating.is_empty(),
    }
}

/// The random pages a picture stayed in that had floated over one view only: the user's next
/// scroll took its place out of the view before a second view could show what was under it.
const SEEN_ONCE: [usize; 18] = [
    49, 227, 1856, 4149, 5688, 7734, 7859, 9413, 11149, 11818, 12210, 13731, 15529, 20502, 20769,
    22965, 23304, 28790,
];

/// A few of those on which Facet's own notches of more than half a view did the same.
const SEEN_ONCE_BY_AUTO: [usize; 6] = [13, 61, 120, 339, 544, 984];

/// The page glides from view to view, and the reports on the way show what floats: nothing
/// of it stays.
#[test]
fn a_floating_picture_seen_in_one_view_never_stays() {
    for glide in [150, 400] {
        for (auto, seeds) in [(false, &SEEN_ONCE[..]), (true, &SEEN_ONCE_BY_AUTO[..])] {
            for seed in seeds {
                let hand = Hand { auto, glide };
                assert_eq!(roll(*seed, hand).wrong, 0, "page {seed}, {hand:?}");
            }
        }
    }
}

/// The same with a short step: the bar at the top covers the place in the next view.
#[test]
fn a_floating_picture_whose_place_goes_under_a_bar_never_stays() {
    let hand = Hand {
        auto: false,
        glide: 150,
    };
    let mut page = Rolled::new(0, hand);
    let over = |id, x, y, shows| Floating { id, x, y, shows };
    page.floating = vec![
        over(1, 0..VW, 0..16, 0..9999),
        over(2, 20..28, 42..50, 20..21),
    ];
    page.on_page.clear();
    (page.total, page.limit) = (58 + VH, 1000);
    page.body = (0..VW * page.total)
        .flat_map(|i| (i as u32 * 37).to_le_bytes())
        .collect();
    let ms = Duration::from_millis;
    page.scrolls = vec![
        (page.start + ms(REST), 0, 20),
        (page.start + ms(2 * REST + 150), 20, 58),
    ];
    let own = page.body[62 * VW * 4..70 * VW * 4].to_vec();
    let mut clock = Fixed {
        now: Rc::clone(&page.now),
        script: vec![(page.start + ms(4 * REST), Control::Done)],
    };
    let (_tx, rx) = channel();
    let options = Options {
        auto: false,
        max_height: 1000,
    };
    let outcome = run(&mut page, &mut clock, &rx, options, &mut |_| {});
    let rows = outcome.picture.expect("a picture").bgra;
    // Only the last view taken may show it: that one, or the page's own rows.
    let height = rows.len() / (VW * 4);
    assert!(
        height == 20 + VH || rows[62 * VW * 4..70 * VW * 4] == own,
        "{height} rows with a stale picture"
    );
}

/// What each report says of a picture that shows at rows 50 to 60 of a view of 80, joined at
/// position 100, when the next view to join is at 170.
#[test]
fn only_a_report_that_shows_it_counts_against_a_picture() {
    let picture = |id, y: Range<i32>| Part {
        id,
        x: 5..15,
        y,
        media: true,
    };
    let view = |position, parts| Guide {
        position,
        extent: 1000.0,
        parts,
    };
    let floated = |reports: &[(f64, Vec<Part>, bool)]| {
        let mut places = places::Places::default();
        let old = view(100.0, vec![picture(7, 50..60)]);
        places.note(100.0, &old.parts, true);
        places.joined(&old, 80, false);
        for (at, pictures, whole) in reports {
            places.note(*at, pictures, *whole);
        }
        places.note(170.0, &[], true);
        places.floated(&old, &view(170.0, Vec::new()))
    };
    assert!(
        !floated(&[]),
        "nothing seen on the way: as if it were the page's own"
    );
    assert!(
        floated(&[(120.0, vec![picture(7, 50..60)], true)]),
        "it stood still"
    );
    assert!(floated(&[(120.0, vec![], true)]), "gone, its place in view");
    assert!(
        !floated(&[(120.0, vec![], false)]),
        "the report left something out"
    );
    assert!(
        !floated(&[(120.0, vec![picture(7, 30..40)], true)]),
        "it moved with the page"
    );
    assert!(
        !floated(&[(120.0, vec![picture(8, 30..40)], true)]),
        "the same row, built anew"
    );
    assert!(
        !floated(&[(158.0, vec![], true)]),
        "a list dropped it as it left the view"
    );
}

/// All 30,000 pages, for a change to the joining (`VANISH_AUTO`, `VANISH_GLIDE`,
/// `VANISH_COUNT`, `VANISH_OUT` for a line per page). Prints; asserts only that no row is
/// wrong. With `VANISH_GLIDE=0` the page jumps: nothing on the way shows what floats, and
/// on some pages it stays.
#[test]
#[ignore = "a minute of work: 30,000 random pages"]
fn random_pages_scrolled_by_hand() {
    let var = |name: &str| std::env::var(name).ok();
    let number = |name: &str, or| var(name).and_then(|v| v.parse().ok()).unwrap_or(or);
    let count = number("VANISH_COUNT", 30_000);
    let hand = Hand {
        auto: number("VANISH_AUTO", 0) == 1,
        glide: number("VANISH_GLIDE", 150) as u64,
    };
    let mut all: Vec<(usize, Rolling)> = std::thread::scope(|scope| {
        let part = |t| move || (t..count).step_by(4).map(|s| (s, roll(s, hand))).collect();
        let parts: Vec<_> = (0..4)
            .map(|t| scope.spawn::<_, Vec<(usize, Rolling)>>(part(t)))
            .collect();
        parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
    });
    all.sort_by_key(|(seed, _)| *seed);
    let tally = |f: &dyn Fn(&Rolling) -> bool| all.iter().filter(|(_, r)| f(r)).count();
    let wrong: Vec<usize> = all.iter().filter(|r| r.1.wrong > 0).map(|r| r.0).collect();
    println!(
        "{hand:?}: {count} pages; wrong {} ({} rows); lost {}, of them without a floating \
         picture {}; limit {}; most scrolls {}; wrong: {wrong:?}",
        wrong.len(),
        all.iter().map(|r| r.1.wrong).sum::<usize>(),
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
