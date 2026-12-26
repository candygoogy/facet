//! Random pages as people have them (articles, code, tables, cards, a chat, wide gaps, lists
//! whose rows differ in a number, a feed) under a fixed head, with a bubble in the corner and
//! pictures that come late, scrolled as hands scroll: in bursts, with pauses, and back again
//! when the place is lost. On a busy PC the window or the report is behind for a while.

use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::late::Time;
use super::*;

/// A setting of the search, as `REAL_COUNT=1000`.
fn number(name: &str, or: usize) -> usize {
    let set = std::env::var(format!("REAL_{name}")).ok();
    set.and_then(|v| v.parse().ok()).unwrap_or(or)
}

struct Random(u64);

impl Random {
    fn new(seed: usize) -> Random {
        let spread = (seed as u64 + 1).wrapping_mul(0x94D0_49BB_1331_11EB);
        let mut r = Random(0x9E37_79B9_7F4A_7C15 ^ spread);
        for _ in 0..5 {
            r.below(9);
        }
        r
    }

    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n.max(1)
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    /// From a to b, evenly on a scale of logarithms: short ones as often as long ones.
    fn spread(&mut self, a: f64, b: f64) -> f64 {
        a * (b / a).powf(self.below(100_000) as f64 / 100_000.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Article,
    Code,
    Table,
    Cards,
    Chat,
    Gaps,
    Count,
    Feed,
}

const KINDS: [Kind; 8] = [
    Kind::Article,
    Kind::Code,
    Kind::Table,
    Kind::Cards,
    Kind::Chat,
    Kind::Gaps,
    Kind::Count,
    Kind::Feed,
];

/// A piece of the page.
struct Block {
    rows: Vec<u8>,
    media: bool,
    /// It has no room on the page until it has been near the view for so many milliseconds.
    late: Option<u64>,
    /// It is a grey box until then.
    grey: Option<u64>,
}

impl Block {
    fn new(rows: Vec<u8>, media: bool) -> Block {
        Block {
            rows,
            media,
            late: None,
            grey: None,
        }
    }
}

struct Pen {
    w: usize,
    paper: u8,
    ink: u8,
}

impl Pen {
    fn blank(&self, rows: usize) -> Vec<u8> {
        let p = self.paper;
        [p, p, p, 255].repeat(self.w * rows)
    }

    /// Fills the first `n` colours of the pixels of a rectangle.
    fn fill(&self, to: &mut [u8], x: Range<usize>, y: Range<usize>, n: usize, with: u8) {
        for i in y.flat_map(|y| x.clone().map(move |x| (y * self.w + x) * 4)) {
            to[i..i + n].fill(with);
        }
    }

    /// A character of 7 by 12.
    fn char(&self, to: &mut [u8], c: usize, x: usize, y: usize) {
        let c = c as u64;
        let ink = (c + 1).wrapping_mul(0xD6E8_FEB8_6659_FD93).rotate_left(17) | 0x10;
        let more = (c + 7).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(23);
        for i in 0..84 {
            let bit = if i < 64 {
                ink >> i & 1
            } else {
                more >> (i - 64) & 1
            };
            let (x, y) = (x + i % 7, y + i / 7);
            if bit == 1
                && x < self.w
                && let Some(px) = to.get_mut((y * self.w + x) * 4..(y * self.w + x) * 4 + 4)
            {
                px[..3].fill(self.ink);
            }
        }
    }

    fn word(&self, to: &mut [u8], word: usize, len: usize, x: usize, y: usize) -> usize {
        for k in 0..len {
            self.char(to, (word * 31 + k * 7) % 52, x + k * 8, y);
        }
        x + (len + 1) * 8
    }

    fn number(&self, to: &mut [u8], n: usize, digits: usize, x: usize, y: usize) {
        for k in 0..digits {
            let digit = n / 10_usize.pow((digits - 1 - k) as u32) % 10;
            self.char(to, 60 + digit, x + k * 8, y);
        }
    }

    /// A line of at most `most` words out of `words`.
    fn line(
        &self,
        r: &mut Random,
        high: usize,
        x: Range<usize>,
        words: usize,
        most: usize,
    ) -> Vec<u8> {
        let mut rows = self.blank(high);
        let mut at = x.start;
        for _ in 0..most {
            let word = r.below(words);
            let len = 2 + (word * 5) % 8;
            if at + len * 8 > x.end {
                break;
            }
            at = self.word(&mut rows, word, len, at, high / 2 - 6);
        }
        rows
    }

    fn picture(&self, r: &mut Random, high: usize, across: Range<usize>) -> Vec<u8> {
        let mut rows = self.blank(high);
        let s = r.below(1 << 20);
        for y in 4..high.saturating_sub(4) {
            for x in across.start..across.end.min(self.w) {
                let wave = (x * (3 + s % 5) + y * (2 + s % 7)) / 9;
                let c = (wave + (x * y + s) % 23 + s % 90) as u8;
                let i = (y * self.w + x) * 4;
                rows[i..i + 3].copy_from_slice(&[c, c.wrapping_mul(3) / 2 + 20, 255 - c]);
            }
        }
        rows
    }
}

/// What all of a page's pieces have in common.
struct Style {
    kind: Kind,
    pen: Pen,
    /// Where the text stands.
    x: Range<usize>,
    /// The height of a line.
    high: usize,
    numbered: bool,
    card: usize,
    /// How many of a card's ten lines are like no other's.
    own: usize,
}

impl Style {
    fn new(r: &mut Random, w: usize) -> Style {
        let kind = match (r.below(8), number("KIND", 8)) {
            (any, 8) => KINDS[any],
            (_, only) => KINDS[only],
        };
        let dark = kind == Kind::Gaps || r.chance(30);
        let (paper, ink) = if dark { (18, 215) } else { (250, 40) };
        let left = 24 + r.below(5) * 16;
        let right = w - 24 - r.below(3) * 16;
        Style {
            kind,
            pen: Pen { w, paper, ink },
            x: left..right,
            high: 18 + r.below(11),
            numbered: r.chance(50),
            card: 90 + r.below(300),
            own: 0,
        }
    }

    /// The page's next piece, the `n`th; a feed's post is up to three.
    fn piece(&self, r: &mut Random, n: usize, to: &mut Vec<Block>) {
        let (pen, high) = (&self.pen, self.high);
        let (left, right) = (self.x.start, self.x.end);
        let rows = match self.kind {
            Kind::Article | Kind::Gaps => {
                if self.kind == Kind::Article && r.chance(10) {
                    let rows = 160 + r.below(400);
                    to.push(Block::new(pen.picture(r, rows, self.x.clone()), true));
                    return;
                }
                let mut v = Vec::new();
                if r.chance(18) {
                    v.extend(pen.blank(20));
                    v.extend(pen.line(r, 40, left..right / 2, 200, 4));
                }
                let gaps = self.kind == Kind::Gaps;
                let lines = if gaps { 1 + r.below(2) } else { 2 + r.below(7) };
                for _ in 0..lines {
                    v.extend(pen.line(r, high, left..right, 200, 40));
                }
                v.extend(pen.blank(if gaps { 60 + r.below(500) } else { 16 }));
                v
            }
            Kind::Code => {
                let x = left + 48 + r.below(5) * 32;
                let mut v = match r.below(10) {
                    0..=2 => pen.blank(high),
                    3..=4 => {
                        let mut v = pen.blank(high);
                        pen.char(&mut v, 77, x, high / 2 - 6);
                        v
                    }
                    _ => {
                        let most = 1 + r.below(8);
                        pen.line(r, high, x..right, 45, most)
                    }
                };
                if self.numbered {
                    pen.number(&mut v, n, 4, left, high / 2 - 6);
                }
                v
            }
            Kind::Table => {
                let tall = high + 12;
                let mut v = pen.blank(tall);
                if n.is_multiple_of(2) {
                    pen.fill(&mut v, 0..pen.w, 0..tall, 1, pen.paper - 8);
                }
                for column in 0..5 {
                    let x = left + column * (right - left) / 5;
                    if column == 1 {
                        pen.word(&mut v, r.below(6), 6, x, tall / 2 - 6);
                    } else {
                        let k = if r.chance(70) { r.below(9999) } else { 0 };
                        pen.number(&mut v, k, 4, x, tall / 2 - 6);
                    }
                }
                pen.fill(&mut v, 0..pen.w, 0..1, 1, 120);
                v
            }
            Kind::Cards => self.a_card(r, n),
            Kind::Chat => {
                let x = if r.chance(45) {
                    left + (right - left) / 3
                } else {
                    left
                };
                let mut v = Vec::new();
                for _ in 0..=r.below(4) {
                    v.extend(pen.line(r, high, x..right, 120, 12));
                }
                v.extend(pen.blank(14 + r.below(3) * 8));
                v
            }
            Kind::Count => {
                let tall = high + 20;
                let mut v = pen.blank(tall);
                for k in 0..5 {
                    pen.word(&mut v, 3 + k, 7, left + k * 72, tall / 2 - 6);
                }
                pen.number(&mut v, n, 4, left + 400, tall / 2 - 6);
                pen.fill(&mut v, left..right, tall - 1..tall, 3, 130);
                v
            }
            Kind::Feed => {
                let mut v = pen.blank(12);
                let mut name = pen.blank(48);
                pen.fill(&mut name, left..left + 40, 4..44, 2, (n * 29) as u8);
                pen.fill(&mut name, left..left + 40, 4..44, 1, (n * 53) as u8);
                pen.word(&mut name, r.below(80), 7, left + 56, 10);
                pen.word(&mut name, 9, 4, left + 130, 10);
                v.extend(name);
                for _ in 0..=r.below(5) {
                    v.extend(pen.line(r, high, left + 56..right, 200, 30));
                }
                to.push(Block::new(v, false));
                if r.chance(60) {
                    let rows = 180 + r.below(420);
                    to.push(Block::new(pen.picture(r, rows, left + 56..right), true));
                }
                let mut v = pen.blank(36);
                for k in 0..5 {
                    pen.char(&mut v, 80 + k, left + 56 + k * 100, 12);
                    pen.number(&mut v, r.below(900), 3, left + 70 + k * 100, 12);
                }
                pen.fill(&mut v, 0..pen.w, 35..36, 1, 100);
                v
            }
        };
        to.push(Block::new(rows, false));
    }

    fn a_card(&self, r: &mut Random, n: usize) -> Vec<u8> {
        let (pen, high, card) = (&self.pen, self.high, self.card);
        let (left, right) = (self.x.start, self.x.end);
        let mut v = pen.blank(card);
        for y in [2, card - 10] {
            pen.fill(&mut v, left..right, y..y + 1, 3, 130);
        }
        let own = r.0 % 10 < self.own as u64;
        let face = if own { (n * 37) as u8 } else { 90 };
        pen.fill(&mut v, left + 16..left + 56, 16..56, 3, face);
        for k in 0..4 {
            pen.word(&mut v, 5 + k, 6, left + 70 + k * 64, 20);
        }
        for line in 0..(card - 76) / high {
            let y = 64 + line * high;
            if line * high + 90 > card {
                break;
            }
            if r.below(10) < self.own {
                let row = pen.w * 4;
                let text = pen.line(r, high, left + 16..right - 16, 200, 30);
                v[y * row..(y + high) * row].copy_from_slice(&text);
            } else {
                for k in 0..6 {
                    let x = left + 16 + k * 56;
                    pen.word(&mut v, 11 + line * 6 + k, 5, x, y + high / 2 - 6);
                }
            }
        }
        v
    }
}

/// Everything about a run that is no matter of chance.
#[derive(Clone, Copy, Debug)]
struct Setting {
    w: usize,
    h: usize,
    /// How long the page is, in views.
    views: usize,
    auto: bool,
    touch: bool,
    /// Pictures without a room kept for them, per hundred pieces of the page.
    late: usize,
    /// How many of a hundred scrolls leave the window or the report behind, and for how long
    /// at most.
    stall: usize,
    longest: usize,
}

impl Setting {
    fn from_env() -> Setting {
        Setting {
            w: number("W", 640),
            h: number("H", 1000),
            views: number("VIEWS", 6),
            auto: number("AUTO", 0) == 1,
            touch: number("TOUCH", 0) == 1,
            late: number("LATE", 0),
            stall: number("STALL", 10),
            longest: number("LONGEST", 800),
        }
    }
}

struct Sheet {
    kind: Kind,
    blocks: Vec<Block>,
    head: usize,
    bubble: Option<usize>,
}

impl Sheet {
    fn new(seed: usize, set: Setting) -> Sheet {
        let mut r = Random::new(seed);
        let mut style = Style::new(&mut r, set.w);
        let mut n = 1 + r.below(900);
        style.own = [0, 2, 5, 10][r.below(4)];
        let mut blocks = Vec::new();
        let mut total = 0;
        while total < set.h * set.views {
            n += 1;
            let first = blocks.len();
            style.piece(&mut r, n, &mut blocks);
            let new = blocks[first..].iter().map(|b| b.rows.len());
            total += new.sum::<usize>() / (set.w * 4);
            if set.late > 0 && r.chance(set.late) && total > 200 {
                let rows = 90 + r.below(260);
                let rows = style.pen.picture(&mut r, rows, style.x.clone());
                blocks.push(Block {
                    media: r.chance(60),
                    late: Some(r.spread(150.0, 3000.0) as u64),
                    ..Block::new(rows, false)
                });
            }
        }
        let grey = number("GREY", 0);
        for b in blocks.iter_mut().filter(|b| b.media && b.late.is_none()) {
            if r.chance(grey) {
                b.grey = Some(r.spread(100.0, 1500.0) as u64);
            }
        }
        let foot = 80 + r.below(200);
        let foot = style.pen.line(&mut r, foot, style.x.clone(), 200, 20);
        blocks.push(Block::new(foot, false));
        Sheet {
            kind: style.kind,
            blocks,
            head: if r.chance(number("HEAD", 50)) {
                48 + r.below(70)
            } else {
                0
            },
            bubble: r.chance(number("BUBBLE", 15)).then_some(60),
        }
    }
}

/// Who is behind for a while: the window with its picture, the report, or no answer at all.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Behind {
    Window,
    Report,
    Silent,
}

struct Glide {
    start: Instant,
    from: f64,
    to: f64,
    /// In milliseconds.
    long: f64,
}

struct Real {
    now: Rc<Cell<Instant>>,
    start: Instant,
    set: Setting,
    sheet: Sheet,
    head: Vec<u8>,
    glides: Vec<Glide>,
    /// When a block came, which, and how far the browser moved the page for it.
    came: Vec<(Instant, usize, f64)>,
    /// Blocks that came and showed in a view that stood still.
    shown: Vec<bool>,
    near: Vec<Option<Instant>>,
    stalls: Vec<(Range<Instant>, Behind)>,
    r: Random,
    /// By hand: when the user scrolls next.
    user: Option<Instant>,
    lost: Rc<Cell<bool>>,
    done: Rc<Cell<bool>>,
    /// The hand gave up before the page's end.
    gave_up: Rc<Cell<bool>>,
    turns: usize,
    at_end: Option<Instant>,
    notch: usize,
    shows: Rc<Cell<usize>>,
}

const TURNS: usize = 500;

fn ms(n: f64) -> Duration {
    Duration::from_millis(n as u64)
}

fn in_ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

impl Real {
    fn tall(&self, i: usize) -> usize {
        self.sheet.blocks[i].rows.len() / (self.set.w * 4)
    }

    fn has_come(&self, i: usize, when: Instant) -> bool {
        self.came.iter().any(|c| c.1 == i && c.0 <= when)
    }

    fn there(&self, i: usize, when: Instant) -> bool {
        self.sheet.blocks[i].late.is_none() || self.has_come(i, when)
    }

    fn is_grey(&self, i: usize, when: Instant) -> bool {
        self.sheet.blocks[i].grey.is_some() && !self.has_come(i, when)
    }

    fn grey(&self, rows: &mut [u8]) {
        let row = self.set.w * 4;
        for px in rows
            .chunks_mut(row)
            .flat_map(|r| r[240..row - 240].chunks_mut(4))
        {
            px[..3].fill(128);
        }
    }

    fn total(&self, when: Instant) -> usize {
        let there = (0..self.sheet.blocks.len()).filter(|i| self.there(*i, when));
        there.map(|i| self.tall(i)).sum()
    }

    fn at(&self, when: Instant) -> usize {
        let Some(g) = self.glides.iter().rev().find(|g| g.start <= when) else {
            return 0;
        };
        let left = (1.0 - in_ms(when - g.start) / g.long).max(0.0);
        let moved = self.came.iter().filter(|c| c.0 <= when && c.0 > g.start);
        let at = g.from + (g.to - g.from) * (1.0 - left.powi(3)) + moved.map(|c| c.2).sum::<f64>();
        let most = (self.total(when) - self.set.h) as f64;
        at.clamp(0.0, most).round() as usize
    }

    /// The moment the window or the report shows: a little ago, or when it fell behind.
    fn moment(&self, who: Behind) -> Instant {
        let lag = if who == Behind::Window { 20.0 } else { 60.0 };
        let now = self.now.get();
        let now = now.checked_sub(ms(lag)).unwrap_or(now).max(self.start);
        let stalls = self.stalls.iter();
        let behind = stalls.filter(|s| s.1 == who && s.0.contains(&now));
        behind.map(|s| s.0.start).min().unwrap_or(now)
    }

    /// The scroll under way, if one is.
    fn glide(&self) -> Option<&Glide> {
        let now = self.now.get();
        let last = self.glides.last();
        last.filter(|g| in_ms(now - g.start) < g.long)
    }

    fn go(&mut self, by: f64, long: f64) {
        let now = self.now.get();
        let from = self.at(now) as f64;
        // A turn of the wheel on the way goes on from where the last one was to end.
        let same = self.glide().filter(|g| (g.to - g.from) * by > 0.0);
        let goal = same.map_or(from, |g| g.to) + by;
        let most = (self.total(now) - self.set.h) as f64;
        self.glides.push(Glide {
            start: now,
            from,
            to: goal.clamp(0.0, most),
            long,
        });
        if !self.r.chance(self.set.stall) {
            return;
        }
        let start = now + ms(self.r.below(250) as f64);
        let end = start + ms(self.r.spread(80.0, self.set.longest as f64));
        let who = if self.r.chance(15) {
            Behind::Silent
        } else if self.r.chance(50) {
            Behind::Window
        } else {
            Behind::Report
        };
        self.stalls.push((start..end, who));
    }

    fn pass(&mut self, long: u64) {
        let now = self.now.get() + Duration::from_millis(long);
        self.now.set(now);
        let (at, h) = (self.at(now), self.set.h);
        let mut y = 0;
        for i in 0..self.sheet.blocks.len() {
            let rows = self.tall(i);
            let (there, grey) = (self.there(i, now), self.is_grey(i, now));
            let b = &self.sheet.blocks[i];
            let (wait, near) = if there {
                (b.grey, grey && y < at + h + h / 8 && y + rows > at)
            } else {
                (b.late, y < at + h + h / 4)
            };
            let comes = near && {
                let since = *self.near[i].get_or_insert(now);
                wait.is_some_and(|w| now - since >= Duration::from_millis(w))
            };
            if comes {
                // The browser keeps the view in place when something comes above it.
                let moves = if !there && y <= at { rows as f64 } else { 0.0 };
                self.came.push((now, i, moves));
            }
            if there || comes {
                y += rows;
            }
        }
        if self.user.is_some_and(|t| t <= now) {
            self.turn();
        }
    }

    fn pause(&mut self) -> f64 {
        if self.r.chance(12) {
            self.r.spread(2000.0, 6000.0)
        } else {
            self.r.spread(250.0, 2000.0)
        }
    }

    /// The user's next turn of the wheel, swipe or look at the picture.
    fn turn(&mut self) {
        let now = self.now.get();
        self.turns += 1;
        let more = self.at(now) + self.set.h < self.total(now);
        let moving = self.glide().is_some();
        if self.lost.get() || more {
            self.at_end = None;
        }
        let wait = if self.turns >= TURNS {
            self.gave_up.set(true);
            self.done.set(true);
            None
        } else if self.lost.get() {
            let turns = 1 + self.r.below(2);
            self.go(-((turns * self.notch) as f64), 150.0);
            Some(700.0 + self.r.below(900) as f64)
        } else if more && self.set.touch {
            let by = self.r.spread(0.15, 1.1) * self.set.h as f64;
            let long = 350.0 + self.r.below(700) as f64;
            self.go(by, long);
            Some(long + self.pause())
        } else if more {
            // A wheel turns in bursts, mostly of less than a view.
            self.go(self.notch as f64, 140.0);
            Some(if self.r.chance(62) {
                60.0 + self.r.below(110) as f64
            } else {
                140.0 + self.pause()
            })
        } else if moving {
            Some(30.0)
        } else {
            let since = *self.at_end.get_or_insert(now);
            let looks = now - since < ms(number("DONE", 2500) as f64);
            self.done.set(!looks);
            looks.then_some(20.0)
        };
        self.user = wait.map(|w| now + ms(w));
    }

    /// The picture's rows that are not the page's, and how many of the page's last rows are
    /// not in it. A block that came late may be there or not. What lies in the bubble's
    /// columns is not looked at, and neither are the head's rows at the top.
    fn check(&self, picture: &[u8]) -> (Vec<usize>, usize, bool) {
        let row = self.set.w * 4;
        let side = self.sheet.bubble.map_or(row, |b| row - (b + 40) * 4);
        let blocks = &self.sheet.blocks;
        let own = blocks.iter().enumerate();
        let rows: Vec<(usize, &[u8])> = own
            .flat_map(|(i, b)| b.rows.chunks(row).map(move |r| (i, r)))
            .collect();
        let begins = |i: usize| rows.partition_point(|r| r.0 < i);
        let old = Cell::new(false);
        let same = |at: usize, shown: &[u8]| {
            rows.get(at).is_some_and(|(i, own)| {
                let grey = || {
                    let mut own = own.to_vec();
                    self.grey(&mut own);
                    own[..side] == shown[..side]
                };
                let still = own[..side] != shown[..side] && blocks[*i].grey.is_some() && grey();
                old.set(old.get() || (still && self.shown[*i]));
                own[..side] == shown[..side] || still
            })
        };
        let (mut at, mut wrong) = (0, Vec::new());
        for (y, shown) in picture.chunks(row).enumerate() {
            if y >= self.head.len() / row && !same(at, shown) {
                if let Some((i, _)) = rows.get(at)
                    && blocks[*i].late.is_some()
                    && at - begins(*i) <= 8
                {
                    // It was not there yet; its first rows are blank as others are.
                    old.set(old.get() || self.shown[*i]);
                    at = begins(*i + 1) + at - begins(*i);
                }
                if !same(at, shown) {
                    wrong.push(y);
                }
            }
            at += 1;
        }
        let rest = rows.iter().skip(at);
        let missing = rest.filter(|r| blocks[r.0].late.is_none()).count();
        (wrong, missing, old.get())
    }
}

impl Page for Real {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        self.pass(4);
        let now = self.now.get();
        let silent = |s: &(Range<Instant>, Behind)| s.1 == Behind::Silent && s.0.contains(&now);
        if self.stalls.iter().any(silent) {
            self.pass(250);
            return Err(ReportError::TimedOut);
        }
        let when = self.moment(Behind::Report);
        let (at, total) = (self.at(when) as i32, self.total(when) as f64);
        let (w, h) = (self.set.w as i32, self.set.h as i32);
        let part =
            |id, x: Range<i32>, y: Range<i32>, media| snip_capture::scroll_report::ReportPart {
                id,
                rect: Rect {
                    left: 100 + x.start,
                    top: 200 + y.start,
                    right: 100 + x.end,
                    bottom: 200 + y.end,
                },
                media,
                control: 0,
            };
        let mut parts = Vec::new();
        let head = (self.head.len() / (self.set.w * 4)) as i32;
        if head > 0 {
            parts.push(part(1, 0..w, 0..head, false));
            parts.push(part(2, 20..120, 10..head - 10, false));
        }
        if let Some(b) = self.sheet.bubble {
            let b = b as i32 + 20;
            parts.push(part(3, w - b..w - 20, h - b..h - 20, false));
        }
        let mut y = -at;
        for (i, b) in self.sheet.blocks.iter().enumerate() {
            if !self.there(i, when) {
                continue;
            }
            let rows = self.tall(i) as i32;
            if y < h && y + rows > 0 {
                let media = b.media && !self.is_grey(i, when);
                parts.push(part(100 + i as u64, 30..w - 30, y + 4..y + rows - 4, media));
            }
            y += rows;
        }
        Ok(ScrollReport {
            owner: 1,
            rect: self.crop(),
            percent: (f64::from(at) / (total - f64::from(h)) * 100.0).min(100.0),
            view: f64::from(h) / total * 100.0,
            parts,
            truncated: false,
        })
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        self.pass(12);
        let when = self.moment(Behind::Window);
        let (at, row, h) = (self.at(when), self.set.w * 4, self.set.h);
        self.shows.set(at);
        let mut frame = Vec::with_capacity(h * row);
        let (mut y, stands) = (0, self.glide().is_none());
        for (i, b) in self.sheet.blocks.iter().enumerate() {
            if y >= at + h || !self.there(i, when) {
                continue;
            }
            let rows = self.tall(i);
            let shown = at.max(y)..(at + h).min(y + rows);
            // More of it than a cell or two, and clear of the head.
            let clear = shown.end > at + self.head.len() / row + 40;
            self.shown[i] |= stands && clear && shown.len() > 40 && self.has_come(i, when);
            if shown.start < shown.end {
                let from = frame.len();
                frame.extend_from_slice(&b.rows[(shown.start - y) * row..(shown.end - y) * row]);
                if self.is_grey(i, when) {
                    self.grey(&mut frame[from..]);
                }
            }
            y += rows;
        }
        frame[..self.head.len()].copy_from_slice(&self.head);
        if let Some(b) = self.sheet.bubble {
            for y in h - b - 20..h - 20 {
                for x in self.set.w - b - 20..self.set.w - 20 {
                    let i = y * row + x * 4;
                    frame[i..i + 3].copy_from_slice(&[30, (x * y % 90) as u8, 200]);
                }
            }
        }
        Some(frame)
    }

    fn crop(&self) -> Rect {
        Rect {
            left: 100,
            top: 200,
            right: 100 + self.set.w as i32,
            bottom: 200 + self.set.h as i32,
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
        self.go(f64::from(notches) * self.notch as f64, 200.0);
        Ok(())
    }

    fn covered(&mut self) -> bool {
        false
    }
}

struct Ending {
    seed: usize,
    kind: Kind,
    end: End,
    wrong: Vec<usize>,
    missing: usize,
    /// The picture lacks something that came and showed.
    old: bool,
    /// The user knows that the page is not whole.
    told: bool,
    /// A line at the end says that something is wrong with the picture.
    said: bool,
    lost: usize,
    took: Duration,
}

fn scrolled(seed: usize, set: Setting, keep: Option<&Path>) -> Ending {
    let sheet = Sheet::new(seed, set);
    let mut r = Random::new(seed + 5_000_000);
    let mut head = Vec::new();
    if sheet.head > 0 {
        let pen = Pen {
            w: set.w,
            paper: 235,
            ink: 20,
        };
        head = pen.line(&mut r, sheet.head, 20..set.w - 20, 200, 6);
        let line = head.len() - set.w * 4;
        head[line..].fill(90);
    }
    let now = clock();
    let start = now.get();
    let (lost, done, gave_up) = (Rc::default(), Rc::default(), Rc::default());
    let mut page = Real {
        now: Rc::clone(&now),
        start,
        set,
        head,
        glides: Vec::new(),
        came: Vec::new(),
        shown: vec![false; sheet.blocks.len()],
        near: vec![None; sheet.blocks.len()],
        stalls: Vec::new(),
        notch: [100, 100, 120, 133, 150, 200, 267][r.below(7)],
        r,
        user: (!set.auto).then_some(start + Duration::from_millis(900)),
        lost: Rc::clone(&lost),
        done: Rc::clone(&done),
        gave_up: Rc::clone(&gave_up),
        turns: 0,
        at_end: None,
        shows: Rc::default(),
        sheet,
    };
    let mut clock = Time {
        now,
        done,
        until: start + Duration::from_secs(1500),
        closes: false,
        closed: false,
    };
    let (_tx, rx) = channel();
    let options = Options {
        auto: set.auto,
        max_height: 100_000,
    };
    if let Some(dir) = keep {
        let shows = Rc::clone(&page.shows);
        trace::start(dir, move || Some(shows.get() as i64));
    }
    let mut times = 0;
    let outcome = run(&mut page, &mut clock, &rx, options, &mut |e| {
        if let ScrollEvent::Progress { mode, .. } = e {
            let waits = mode == Mode::Waiting;
            times += usize::from(waits && !lost.replace(waits));
            lost.set(waits);
        }
    });
    trace::finish(keep.is_some());
    let early = matches!(outcome.end, End::Early(_)) || outcome.says.is_some();
    let said = matches!(outcome.end, End::Early(_)) || outcome.says.is_some();
    let picture = outcome.picture.map(|p| p.bgra).unwrap_or_default();
    let (wrong, missing, old) = page.check(&picture);
    Ending {
        seed,
        kind: page.sheet.kind,
        end: outcome.end,
        wrong,
        missing,
        old,
        told: early || lost.get() || gave_up.get(),
        said,
        lost: times,
        took: clock.now().duration_since(start),
    }
}

/// For a change to the joining: `REAL_COUNT` pages from `REAL_FROM` on, by hand or with
/// `REAL_AUTO=1`, in a view of `REAL_W` by `REAL_H`; the rest as in [`Setting`].
#[test]
#[ignore = "minutes of work: pages of full size"]
fn random_real_pages() {
    let set = Setting::from_env();
    let (from, count) = (number("FROM", 0), number("COUNT", 200));
    let say = |e: &Ending| {
        let (first, last) = (e.wrong.first(), e.wrong.last());
        println!(
            "  page {} {:?}: {:?}, wrong {} {first:?} to {last:?}, missing {}, told {}, said {}, lost {}",
            e.seed,
            e.kind,
            e.end,
            e.wrong.len(),
            e.missing,
            e.told,
            e.said,
            e.lost
        );
    };
    if let Ok(dir) = std::env::var("REAL_KEEP") {
        say(&scrolled(from, set, Some(Path::new(&dir))));
        return;
    }
    let next = AtomicUsize::new(from);
    let work = || {
        let pages = std::iter::repeat_with(|| next.fetch_add(1, Ordering::Relaxed));
        let pages = pages.take_while(|seed| *seed < from + count);
        pages.map(|s| scrolled(s, set, None)).collect::<Vec<_>>()
    };
    let mut all: Vec<Ending> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..number("THREADS", 6))
            .map(|_| scope.spawn(work))
            .collect();
        let ended = threads.into_iter().flat_map(|t| t.join().unwrap());
        ended.collect()
    });
    all.sort_by_key(|e| e.seed);
    let silent = |e: &&Ending| e.missing > 2 && !e.told;
    let bad = all.iter().filter(|e| !e.wrong.is_empty() || silent(e));
    bad.for_each(say);
    let tally = |f: &dyn Fn(&&Ending) -> bool| all.iter().filter(f).count();
    let wrong = tally(&|e| !e.wrong.is_empty());
    let unsaid = tally(&|e| !e.wrong.is_empty() && !e.said);
    let right = |e: &&Ending| e.wrong.is_empty() && e.missing <= 2;
    println!(
        "{set:?}, {} pages: wrong {wrong}, without a word {unsaid}; right {}, in doubt {} of them, {} without a reason; lack what came, without a word {:?}; short without a word {}; short {}; ended early {}; lost on the way {} ({} times); mean time {:?}",
        all.len(),
        tally(&right),
        tally(&|e| right(e) && e.said),
        tally(&|e| right(e) && e.said && !e.old),
        (all.iter().filter(|e| e.old && !e.said).map(|e| e.seed)).collect::<Vec<_>>(),
        tally(&silent),
        tally(&|e| e.missing > 2),
        tally(&|e| matches!(e.end, End::Early(_))),
        tally(&|e| e.lost > 0),
        all.iter().map(|e| e.lost).sum::<usize>(),
        all.iter().map(|e| e.took).sum::<Duration>() / count as u32,
    );
    assert_eq!(unsaid, 0);
}
