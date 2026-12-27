//! Parts that stand still in columns the page shows in as well: cards, panels, chat boxes and
//! clipped rows whose reported bounds reach past what they paint. Every row is right or the
//! view is refused; a page row that some view showed is never lost without a word.

use super::*;

/// What stands over the page: columns, rows as painted, rows as reported.
type Fixed = (Range<usize>, Range<usize>, Vec<Range<i32>>);

/// How the parts or the page differ from plain ones that never change.
#[derive(Clone, Copy, PartialEq)]
enum Twist {
    None,
    /// What the lower part of the first one paints changes on the way.
    Late,
    /// The first one becomes taller, or less tall, on the way.
    Grows,
    Shrinks,
    /// It is gone on the way.
    Stops,
    /// The page has nothing in those columns, or these rows of it only.
    Ground(usize, usize),
}

struct Seen {
    joined: bool,
    /// Rows that some view showed and the picture does not have, and rows that no view did.
    wrong: Vec<usize>,
    never: usize,
}

/// Scrolls a made-up page four times by `step`.
fn seen((w, h): (usize, usize), step: usize, fixed: &[Fixed], twist: Twist) -> Seen {
    let half = 2 * step;
    let ink = |x: usize, y: usize| [(y * 71 + x * 13) as u8, y as u8, (y / 256) as u8, 255];
    let page = |x: usize, y: usize| match twist {
        Twist::Ground(from, to)
            if fixed[0].0.start - 16 <= x && x < fixed[0].0.end && !(from..to).contains(&y) =>
        {
            [250; 4]
        }
        _ => ink(x, y),
    };
    let less = |off| twist == Twist::Grows && off < half || twist == Twist::Shrinks && off >= half;
    let gone = |off| twist == Twist::Stops && off >= half;
    let over = |x: usize, r: usize, off: usize| {
        let at = |(i, (x0, y, _)): (usize, &Fixed)| {
            x0.contains(&x) && y.contains(&r) && !(i == 0 && less(off) && r + 20 >= y.end)
        };
        !gone(off) && fixed.iter().enumerate().any(at)
    };
    let paint = |x: usize, r: usize, off: usize| {
        let late = twist == Twist::Late && off >= half && r >= h / 2;
        ink(x, r + 2048 + if late { 512 } else { 0 })
    };
    let mut s = Stitcher::new(w, h, 4096).expect("a stitcher");
    let mut views = Vec::new();
    for off in (0..=4 * step).step_by(step) {
        let frame: Vec<u8> = (0..h * w)
            .flat_map(|i| {
                let (x, r) = (i % w, i / w);
                if over(x, r, off) {
                    paint(x, r, off)
                } else {
                    page(x, r + off)
                }
            })
            .collect();
        let mut parts = Vec::new();
        for (i, (x, painted, rows)) in fixed.iter().enumerate().filter(|_| !gone(off)) {
            for (k, y) in rows.iter().enumerate() {
                let cut = i == 0 && less(off) && y.end == painted.end as i32;
                parts.push(Part {
                    id: (i * 100 + k) as u64,
                    x: x.start as i32..x.end as i32,
                    y: y.start..y.end - if cut { 20 } else { 0 },
                    media: false,
                });
            }
        }
        // What the page has there is reported too.
        if let Twist::Ground(from, to) = twist
            && from < to
        {
            let y = from as i32 - off as i32..to as i32 - off as i32;
            if y.end > 0 && y.start < h as i32 {
                parts.push(Part {
                    id: 9999,
                    x: fixed[0].0.start as i32..fixed[0].0.end as i32,
                    y,
                    media: false,
                });
            }
        }
        let guide = Guide {
            position: off as f64,
            extent: (4 * step) as f64,
            parts,
        };
        let mut answer = s.push(&frame, Some(guide.clone()));
        if answer == Step::Wait {
            s.stood(Stood::Long);
            answer = s.push(&frame, Some(guide));
        }
        if answer != Step::Accepted(off) {
            break;
        }
        views.push(off);
    }
    let last = *views.last().expect("the first view");
    let (mut wrong, mut never) = (Vec::new(), 0);
    for (r, row) in s.finish().iter().enumerate() {
        let (mut lost, mut unseen) = (false, false);
        for x in (3..w).step_by(8) {
            let got = &row[x * 4..x * 4 + 4];
            // The page's own, or the part where the first view had it or the last one has it.
            if got == page(x, r)
                || (r < h && over(x, r, 0) && got == paint(x, r, 0))
                || (r >= last && over(x, r - last, last) && got == paint(x, r - last, last))
            {
                continue;
            }
            let clear = |v: &usize| r >= *v && r - v < h && !over(x, r - v, *v);
            if views.iter().any(clear) {
                lost = true;
            } else {
                unseen = true;
            }
        }
        if lost {
            wrong.push(r);
        }
        never += usize::from(unseen);
    }
    Seen {
        joined: last == 4 * step,
        wrong,
        never,
    }
}

const SMALL: (usize, usize) = (320, 300);

/// Asserts that the page comes out whole.
fn whole(name: &str, size: (usize, usize), step: usize, fixed: &[Fixed], twist: Twist) {
    let seen = seen(size, step, fixed, twist);
    assert_eq!(seen.wrong, [], "{name}: rows that a view showed");
    assert!(seen.joined, "{name}: refused");
    assert_eq!(seen.never, 0, "{name}: rows that no view showed");
}

/// Asserts that no row is wrong and that the run stopped instead.
fn refused(name: &str, size: (usize, usize), step: usize, fixed: &[Fixed], twist: Twist) {
    let seen = seen(size, step, fixed, twist);
    assert_eq!(seen.wrong, [], "{name}: rows that a view showed");
    assert!(!seen.joined, "{name}: rows of the page went by unseen");
}

/// A panel over the page, with a row in it that it clips: the report gives the row past the
/// panel's edge, where the page shows.
#[test]
fn a_clipped_row_hides_no_more_than_it_paints() {
    let panel = |x: Range<usize>, paint, child| vec![(x, 0..paint, vec![0..paint as i32, child])];
    for (name, x, paint, child, step) in [
        ("above the middle", 192..320, 190, 137..222, 100),
        ("at the left", 0..128, 190, 137..222, 100),
        ("as Edge gave it", 192..320, 160, 119..190, 133),
        ("below the middle", 192..320, 190, 155..223, 100),
        ("a shorter step", 192..320, 190, 155..223, 90),
        ("narrow", 256..320, 190, 155..223, 100),
        ("just under half", 161..320, 190, 137..222, 100),
        ("half", 160..320, 190, 155..223, 100),
    ] {
        whole(name, SMALL, step, &panel(x, paint, child), Twist::None);
    }
    for child in [137..222, 155..223] {
        for twist in [Twist::Late, Twist::Grows, Twist::Shrinks, Twist::Stops] {
            whole(
                "changing",
                SMALL,
                100,
                &panel(192..320, 190, child.clone()),
                twist,
            );
        }
        let mut two = panel(192..320, 190, child);
        two.push((0..80, 0..190, std::iter::once(0..190).collect()));
        whole("two panels", SMALL, 100, &two, Twist::None);
    }
    // A step so long that rows go from below the view to under the panel.
    for step in [133, 149] {
        let panel = panel(192..320, 190, 155..223);
        refused("a long step", SMALL, step, &panel, Twist::None);
    }
}

/// A box at the foot of the view under another one: what rose from under the first went under
/// the second. That they share a line, or overlap, makes neither a part of the other.
#[test]
fn a_box_that_touches_the_one_above_it_stays_a_box_of_its_own() {
    let boxes = |x: Range<usize>, all: Range<usize>, split: i32, from: i32| {
        (
            x,
            all.clone(),
            vec![all.start as i32..split, from..all.end as i32],
        )
    };
    for from in [314, 315] {
        for x in [800..1000, 0..200] {
            let fixed = [
                (0..1000, 0..64, std::iter::once(0..64).collect()),
                boxes(x, 275..600, 315, from),
            ];
            refused("a chat box", (1000, 600), 267, &fixed, Twist::None);
        }
    }
    for (name, all, split, from) in [
        ("opaque", 0..223, 190, 155),
        ("chat", 0..236, 190, 189),
        ("small", 0..211, 167, 166),
        ("to the foot", 120..300, 190, 189),
    ] {
        for x in [224..320, 256..320] {
            let fixed = [boxes(x, all.clone(), split, from)];
            refused(name, SMALL, 100, &fixed, Twist::None);
        }
    }
}

/// Cards in a column beside the page, as X shows one: a clipped box under a list, whose last
/// row is reported past the column's end. Nothing of the page is in that column, so every
/// step joins, however long.
#[test]
fn cards_on_plain_ground_beside_the_page_hide_nothing() {
    let cards = [(192..320, 0..190, vec![0..190, 10..80, 90..190, 155..222])];
    for step in [50, 100, 133, 149] {
        whole("cards", SMALL, step, &cards, Twist::Ground(0, 0));
    }
}

/// As soon as the page shows something in that column, or has a part there that no view shows
/// clear of the cards, they are taken for what stands over the page again.
#[test]
fn cards_beside_the_page_hide_what_it_has_there() {
    let cards = [(192..320, 0..190, vec![0..190, 10..80, 90..190, 155..222])];
    for (step, from, to) in [
        (100, 430, 450),
        (100, 250, 380),
        (100, 300, 340),
        (133, 300, 340),
    ] {
        let what = Twist::Ground(from, to);
        refused("something of the page", SMALL, step, &cards, what);
    }
    // Reported, and under the cards in the one view that has it.
    let hidden = seen(SMALL, 149, &cards, Twist::Ground(305, 330));
    assert_eq!(hidden.wrong, []);
    assert!(
        !hidden.joined,
        "a part that no view showed went by without a word"
    );
}
