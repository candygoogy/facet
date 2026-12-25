//! Widened random-page search covering the review's page kinds across multiple window heights
//! (from 800 to 2,500 px in the full sweep, and fast compact heights in default `cargo test`):
//! - wide gaps with a tall fixed header,
//! - look-alike card lists with a tall fixed header,
//! - floating chat bubble at the foot,
//! - pictures that load in place after the view was joined (not reported as `media`),
//! - scroll-anchored adverts loading above the view,
//! - window shrink / move during a run,
//! - early "Done" right after a scroll.

use std::ops::Range;

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Video/photo feed whose thumbnails load in place after the view was joined.
    LatePictures,
    /// Feed whose adverts load above the view (scroll anchoring).
    ScrollAnchored,
    /// Look-alike card list with a tall fixed header and a floating foot bubble.
    LookAlikeCards,
    /// Sparse content with wide gaps, a tall fixed header, and a floating foot bubble.
    WideGaps,
}

struct Rng(u64);

impl Rng {
    fn new(seed: usize) -> Rng {
        let mut r =
            Rng(0x9E37_79B9_7F4A_7C15 ^ (seed as u64 + 1).wrapping_mul(0x94D0_49BB_1331_11EB));
        for _ in 0..4 {
            r.below(17);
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

struct LateBox {
    x: Range<usize>,
    y: Range<usize>,
    delay_ms: u64,
    seen_at: Option<Instant>,
}

struct AnchorEvent {
    trigger_y: usize,
    delay_ms: u64,
    add_rows: usize,
    triggered_at: Option<Instant>,
    done: bool,
}

struct SimPage {
    now: Rc<Cell<Instant>>,
    start: Instant,
    w: usize,
    h: usize,
    /// True page rows (`w * 4` bytes per row) in the final state (from the initial top,
    /// ignoring any rows prepended above the view by scroll anchoring).
    rows: Vec<u8>,
    /// Rows prepended above the initial top by scroll anchoring.
    prepended: usize,
    header_h: usize,
    bubble: Option<(Range<usize>, Range<usize>)>,
    late_boxes: Vec<LateBox>,
    anchors: Vec<AnchorEvent>,
    position: usize,
    glide: (Instant, usize, usize),
    /// Simulated window move/resize at `(Instant, Rect)`.
    rect_shift: Option<(Instant, Rect)>,
    /// Hand scrolling state.
    notch: usize,
    next_user: Option<Instant>,
    lost: Rc<Cell<bool>>,
    done: Rc<Cell<bool>>,
    done_delay_ms: u64,
    turns: usize,
    max_turns: usize,
}

fn paint_block(rows: &mut [u8], w: usize, x: Range<usize>, y: Range<usize>, seed: usize) {
    for r in y {
        for c in x.clone() {
            let n = (r * 31 + c * 17 + seed * 97).wrapping_mul(0x9E37_79B1) >> 7;
            let at = (r * w + c) * 4;
            if at + 4 <= rows.len() {
                rows[at..at + 4].copy_from_slice(&[
                    (n as u8).clamp(20, 230),
                    ((n >> 8) as u8).clamp(20, 230),
                    ((n >> 16) as u8).clamp(20, 230),
                    255,
                ]);
            }
        }
    }
}

impl SimPage {
    fn new(
        seed: usize,
        kind: Kind,
        w: usize,
        h: usize,
        auto: bool,
        done_delay_ms: u64,
        rect_shift_ms: Option<(u64, i32, bool)>,
    ) -> SimPage {
        let mut r = Rng::new(seed);
        let total = h * 4 + r.below(h * 2);
        let mut rows = vec![248u8; w * total * 4];
        for px in rows.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let header_h = match kind {
            Kind::LookAlikeCards | Kind::WideGaps => 48 + r.below(64).min(h / 5),
            Kind::LatePictures | Kind::ScrollAnchored => 32 + r.below(24).min(h / 8),
        };
        let bubble = match kind {
            Kind::LookAlikeCards | Kind::WideGaps => {
                let bw = (w / 6).clamp(16, 48);
                let bh = (h / 16).clamp(16, 48);
                Some((w - bw - 8..w - 8, h - bh - 12..h - 12))
            }
            _ => None,
        };
        let mut late_boxes = Vec::new();
        let mut anchors = Vec::new();
        match kind {
            Kind::LatePictures => {
                let card_h = (h / 3).clamp(60, 260);
                let mut y = header_h + 12;
                let mut idx = 1usize;
                while y + card_h < total {
                    // Unique title strip below the thumbnail.
                    let thumb_h = (card_h * 2) / 3;
                    paint_block(&mut rows, w, 12..w - 12, y..y + thumb_h, seed * 100 + idx);
                    paint_block(
                        &mut rows,
                        w,
                        12..w - 12,
                        y + thumb_h + 4..y + card_h - 6,
                        seed * 1000 + idx * 7,
                    );
                    late_boxes.push(LateBox {
                        x: 12..w - 12,
                        y: y..y + thumb_h,
                        delay_ms: 350 + r.below(450) as u64,
                        seen_at: None,
                    });
                    y += card_h + 8;
                    idx += 1;
                }
            }
            Kind::ScrollAnchored => {
                let mut y = header_h + 10;
                let mut idx = 1usize;
                while y + 40 < total {
                    let bh = 28 + r.below(48);
                    paint_block(
                        &mut rows,
                        w,
                        12..w - 12,
                        y..(y + bh).min(total),
                        seed * 500 + idx,
                    );
                    y += bh + 12;
                    idx += 1;
                }
                // Two adverts that load above the view once scrolled past them.
                anchors.push(AnchorEvent {
                    trigger_y: h / 2,
                    delay_ms: 350,
                    add_rows: (h / 4).clamp(40, 260),
                    triggered_at: None,
                    done: false,
                });
                anchors.push(AnchorEvent {
                    trigger_y: h * 2,
                    delay_ms: 350,
                    add_rows: (h / 4).clamp(40, 260),
                    triggered_at: None,
                    done: false,
                });
            }
            Kind::LookAlikeCards => {
                let card_h = (h / 6).clamp(32, 140);
                let mut y = header_h + 10;
                let mut idx = 1usize;
                while y + card_h < total {
                    // Identical card body, only every 9th card has a distinct marker.
                    paint_block(&mut rows, w, 16..w - 16, y..y + card_h - 10, 42);
                    if idx.is_multiple_of(9) {
                        paint_block(&mut rows, w, 20..w / 2, y + 6..y + 18, seed * 31 + idx);
                    }
                    y += card_h;
                    idx += 1;
                }
            }
            Kind::WideGaps => {
                let mut y = header_h + 20;
                let mut idx = 1usize;
                while y + 40 < total {
                    paint_block(&mut rows, w, 16..w - 16, y..y + 24, seed * 77 + idx);
                    y += 40 + r.below((h * 2 / 3).max(40));
                    idx += 1;
                }
            }
        }
        let now = clock();
        let start = now.get();
        let base_rect = Rect {
            left: 100,
            top: 200,
            right: 100 + w as i32,
            bottom: 200 + h as i32,
        };
        let rect_shift = rect_shift_ms.map(|(ms, delta, shrink)| {
            let shifted = if shrink {
                Rect {
                    bottom: base_rect.bottom + delta,
                    ..base_rect
                }
            } else {
                Rect {
                    top: base_rect.top + delta,
                    bottom: base_rect.bottom + delta,
                    ..base_rect
                }
            };
            (start + Duration::from_millis(ms), shifted)
        });
        let notch = (h / 3).clamp(40, 266);
        SimPage {
            now,
            start,
            w,
            h,
            rows,
            prepended: 0,
            header_h,
            bubble,
            late_boxes,
            anchors,
            position: 0,
            glide: (start, 0, 0),
            rect_shift,
            notch,
            next_user: (!auto).then_some(start + Duration::from_millis(950)),
            lost: Rc::new(Cell::new(false)),
            done: Rc::new(Cell::new(false)),
            done_delay_ms,
            turns: 0,
            max_turns: 80,
        }
    }

    fn total_rows(&self) -> usize {
        self.rows.len() / (self.w * 4) + self.prepended
    }

    fn current_pos(&self) -> usize {
        let now = self.now.get();
        let (began, from, to) = self.glide;
        let into = now.saturating_duration_since(began).as_millis().min(150) as i64;
        (from as i64 + (to as i64 - from as i64) * into / 150) as usize
    }

    fn go_by(&mut self, by: i64) {
        let now = self.now.get();
        let from = self.current_pos();
        let max_pos = self.total_rows().saturating_sub(self.h) as i64;
        let to = (from as i64 + by).clamp(0, max_pos) as usize;
        self.glide = (now, from, to);
        self.position = to;
    }

    fn advance_time(&mut self, ms: u64) {
        let now = self.now.get() + Duration::from_millis(ms);
        self.now.set(now);
        let at = self.current_pos();
        // Trigger late boxes as they enter the viewport.
        let orig_top = at.saturating_sub(self.prepended);
        let orig_bot = orig_top + self.h;
        for b in &mut self.late_boxes {
            if b.seen_at.is_none() && b.y.start < orig_bot && b.y.end > orig_top {
                b.seen_at = Some(now);
            }
        }
        // Trigger scroll-anchored adverts above the viewport.
        for a in &mut self.anchors {
            if !a.done {
                if a.triggered_at.is_none() && orig_top >= a.trigger_y {
                    a.triggered_at = Some(now);
                }
                if a.triggered_at
                    .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(a.delay_ms))
                {
                    a.done = true;
                    self.prepended += a.add_rows;
                    self.position += a.add_rows;
                    self.glide.1 += a.add_rows;
                    self.glide.2 += a.add_rows;
                }
            }
        }
        // Drive user hand scrolling.
        if let Some(when) = self.next_user
            && when <= now
        {
            self.turns += 1;
            let at = self.current_pos();
            let max_pos = self.total_rows().saturating_sub(self.h);
            if self.lost.get() && self.turns < self.max_turns {
                self.go_by(-(self.notch as i64));
                self.next_user = Some(now + Duration::from_millis(950));
            } else if at < max_pos && self.turns < self.max_turns {
                let by = (self.notch * 2).min(self.h * 2 / 3);
                self.go_by(by as i64);
                let next_at = (at + by).min(max_pos);
                let rest = if next_at >= max_pos {
                    self.done_delay_ms
                } else {
                    950
                };
                self.next_user = Some(now + Duration::from_millis(rest));
            } else {
                self.done.set(true);
                self.next_user = None;
            }
        }
    }

    /// Count rows in `pic` (excluding the first view's header and the last view's foot bubble)
    /// that show pixels belonging to neither the page row nor its placeholder grey.
    fn wrong_rows(&self, pic: &[u8]) -> usize {
        let stride = self.w * 4;
        let pic_rows = pic.len() / stride;
        let mut wrong = 0;
        let last_view = pic_rows.saturating_sub(self.h);
        for y in self.header_h..pic_rows {
            if y * stride + stride > self.rows.len() {
                wrong += 1;
                continue;
            }
            let got = &pic[y * stride..(y + 1) * stride];
            let exp = &self.rows[y * stride..(y + 1) * stride];
            if got == exp {
                continue;
            }
            let in_bubble = self.bubble.as_ref().is_some_and(|(_bx, by)| {
                let ly = y.saturating_sub(last_view);
                (y >= last_view && by.contains(&ly)) || by.contains(&y)
            });
            let bad = (0..self.w).any(|x| {
                let g = &got[x * 4..x * 4 + 4];
                let e = &exp[x * 4..x * 4 + 4];
                if g == e {
                    return false;
                }
                if in_bubble && self.bubble.as_ref().is_some_and(|(bx, _)| bx.contains(&x)) {
                    return false;
                }
                // Unloaded placeholder grey inside a late box is acceptable (minor), never
                // foreign/wrong rows or header pixels.
                let in_late = self
                    .late_boxes
                    .iter()
                    .any(|b| b.x.contains(&x) && b.y.contains(&y));
                !(in_late && g == [0x27, 0x27, 0x27, 0xff])
            });
            if bad {
                wrong += 1;
            }
        }
        wrong
    }
}

impl Page for SimPage {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        self.advance_time(3);
        let now = self.now.get();
        let crop = self.crop();
        let rect = match self.rect_shift {
            Some((at, r)) if now >= at => r,
            _ => crop,
        };
        let total = self.total_rows() as f64;
        let view_h = f64::from(rect.height());
        let extent = (total - view_h).max(1.0);
        let at = self.current_pos() as f64;
        let mut parts = vec![snip_capture::scroll_report::ReportPart {
            id: 1,
            rect: Rect {
                left: rect.left,
                top: rect.top,
                right: rect.right,
                bottom: rect.top + self.header_h as i32,
            },
            media: false,
            control: 50_026,
        }];
        if let Some((bx, by)) = &self.bubble {
            parts.push(snip_capture::scroll_report::ReportPart {
                id: 2,
                rect: Rect {
                    left: rect.left + bx.start as i32,
                    top: rect.top + by.start as i32,
                    right: rect.left + bx.end as i32,
                    bottom: rect.top + by.end as i32,
                },
                media: false,
                control: 50_000,
            });
        }
        Ok(ScrollReport {
            owner: 1,
            rect,
            percent: (at / extent * 100.0).clamp(0.0, 100.0),
            view: (view_h / total * 100.0).clamp(0.01, 99.99),
            parts,
            truncated: false,
        })
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        self.advance_time(12);
        let now = self.now.get();
        let at = self.current_pos();
        let orig_top = at.saturating_sub(self.prepended);
        let stride = self.w * 4;
        let mut frame = vec![248u8; self.h * stride];
        let crop = self.crop();
        let rect = match self.rect_shift {
            Some((t, r)) if now >= t => r,
            _ => crop,
        };
        for y in 0..self.h {
            let sy = crop.top + y as i32;
            let dst = &mut frame[y * stride..(y + 1) * stride];
            if sy < rect.top || sy >= rect.bottom {
                for px in dst.as_chunks_mut::<4>().0 {
                    *px = [0xde, 0xad, 0xbe, 0xff];
                }
                continue;
            }
            let vy = (sy - rect.top) as usize;
            let page_y = orig_top + vy;
            if page_y * stride + stride <= self.rows.len() {
                dst.copy_from_slice(&self.rows[page_y * stride..(page_y + 1) * stride]);
            }
        }
        // Mask unloaded late boxes with flat grey.
        for b in &self.late_boxes {
            let loaded = b
                .seen_at
                .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(b.delay_ms));
            if !loaded {
                for page_y in b.y.start.max(orig_top)..b.y.end.min(orig_top + self.h) {
                    let y = page_y - orig_top;
                    for px in frame[y * stride + b.x.start * 4..y * stride + b.x.end * 4]
                        .as_chunks_mut::<4>()
                        .0
                    {
                        *px = [0x27, 0x27, 0x27, 0xff];
                    }
                }
            }
        }
        // Paint sticky header (distinct magenta-ish tint so any stamp over text is obvious).
        for y in 0..self.header_h.min(self.h) {
            for x in 0..self.w {
                let at = y * stride + x * 4;
                frame[at..at + 4].copy_from_slice(&[0xcc, 0x00, 0xff, 0xff]);
            }
        }
        // Paint floating chat bubble.
        if let Some((bx, by)) = &self.bubble {
            for y in by.clone() {
                for x in bx.clone() {
                    let at = y * stride + x * 4;
                    frame[at..at + 4].copy_from_slice(&[0xeb, 0x63, 0x25, 0xff]);
                }
            }
        }
        Some(frame)
    }

    fn crop(&self) -> Rect {
        Rect {
            left: 100,
            top: 200,
            right: 100 + self.w as i32,
            bottom: 200 + self.h as i32,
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
        let Plan::Wheel(n) = plan else {
            unreachable!();
        };
        self.go_by(i64::from(n) * self.notch as i64);
        Ok(())
    }

    fn covered(&mut self) -> bool {
        false
    }
}

struct SimClock {
    now: Rc<Cell<Instant>>,
    done: Rc<Cell<bool>>,
    until: Instant,
}

impl Clock for SimClock {
    fn now(&self) -> Instant {
        self.now.get()
    }

    fn wait(&mut self, d: Duration, _: &Receiver<Control>) -> Option<Control> {
        self.now.set(self.now.get() + d);
        (self.done.take() || self.now.get() > self.until).then_some(Control::Done)
    }
}

struct SimResult {
    end: End,
    says: Option<&'static str>,
    pic_rows: usize,
    orig_rows: usize,
    wrong: usize,
    lost_times: usize,
    silent_short: bool,
}

fn run_sim(
    seed: usize,
    kind: Kind,
    w: usize,
    h: usize,
    auto: bool,
    done_delay_ms: u64,
    rect_shift_ms: Option<(u64, i32, bool)>,
) -> SimResult {
    let mut page = SimPage::new(seed, kind, w, h, auto, done_delay_ms, rect_shift_ms);
    let lost = Rc::clone(&page.lost);
    let done = Rc::clone(&page.done);
    let until = page.start + Duration::from_secs(120);
    let mut clock = SimClock {
        now: Rc::clone(&page.now),
        done,
        until,
    };
    let (_tx, rx) = channel();
    let mut lost_times = 0usize;
    let outcome = run(
        &mut page,
        &mut clock,
        &rx,
        Options {
            auto,
            max_height: 100_000,
        },
        &mut |e| {
            if let ScrollEvent::Progress { mode, .. } = e {
                let waits = mode == Mode::Waiting;
                lost_times += usize::from(waits && !lost.replace(waits));
                lost.set(waits);
            }
        },
    );
    let orig_rows = page.rows.len() / (w * 4);
    let pic = outcome.picture.expect("a picture").bgra;
    let pic_rows = pic.len() / (w * 4);
    let wrong = page.wrong_rows(&pic);
    let silent_short =
        pic_rows + 2 < orig_rows && outcome.says.is_none() && !matches!(outcome.end, End::Early(_));
    SimResult {
        end: outcome.end,
        says: outcome.says,
        pic_rows,
        orig_rows,
        wrong,
        lost_times,
        silent_short,
    }
}

/// Fast default check of Part B's widened page kinds across two window heights:
/// late-loading pictures by hand, scroll-anchored adverts, window shrink/move, and early Done.
#[test]
fn widened_part_b_pages_succeed_across_window_heights() {
    for &h in &[240usize, 480] {
        for seed in 0..8 {
            let r = run_sim(seed, Kind::LatePictures, 128, h, false, 950, None);
            assert_eq!(r.wrong, 0, "late pics h={h} seed={seed}");
            assert!(
                r.pic_rows + 2 >= r.orig_rows,
                "late pics h={h} seed={seed}: stuck at {} of {} (lost {})",
                r.pic_rows,
                r.orig_rows,
                r.lost_times
            );

            let r = run_sim(seed, Kind::ScrollAnchored, 128, h, false, 950, None);
            assert_eq!(r.wrong, 0, "anchored h={h} seed={seed}");
            assert!(
                r.pic_rows + 2 >= r.orig_rows,
                "anchored h={h} seed={seed}: stuck at {} of {} (lost {})",
                r.pic_rows,
                r.orig_rows,
                r.lost_times
            );

            // Early Done (300 ms after last scroll): never drops rows silently.
            let r = run_sim(seed, Kind::LatePictures, 128, h, false, 300, None);
            assert_eq!(r.wrong, 0, "early done h={h} seed={seed}");
            assert!(
                !r.silent_short,
                "early done h={h} seed={seed}: dropped {} rows silently",
                r.orig_rows - r.pic_rows
            );
        }
        // Window shrink and move during Auto: must stop with Changed and 0 wrong rows.
        for &(delta, shrink) in &[(-60, true), (60, false)] {
            let r = run_sim(
                100 + h,
                Kind::ScrollAnchored,
                128,
                h,
                true,
                950,
                Some((1500, delta, shrink)),
            );
            assert_eq!(r.end, End::Early(Why::Changed), "h={h} delta={delta}");
            assert_eq!(r.says, Some(CHANGED), "h={h} delta={delta}");
            assert_eq!(r.wrong, 0, "h={h} delta={delta}");
        }
    }
}

/// Full multi-height widened search covering all review page kinds (wide gaps, tall fixed
/// head, look-alike card lists, foot bubble, late pictures, scroll anchoring, early Done,
/// window move/resize) at heights from 800 to 2,500 px.
#[test]
#[ignore = "multi-height widened random search (800..2500 px)"]
fn widened_random_pages() {
    let count: usize = std::env::var("FEEDS_COUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let heights = [800usize, 1100, 1600, 2500];
    let kinds = [
        Kind::LatePictures,
        Kind::ScrollAnchored,
        Kind::LookAlikeCards,
        Kind::WideGaps,
    ];
    for &h in &heights {
        for &kind in &kinds {
            for &auto in &[true, false] {
                let (mut wrong, mut silent_short, mut short, mut lost) = (0, 0, 0, 0);
                for seed in 0..count {
                    let done_ms = if !auto && seed % 2 == 0 { 300 } else { 950 };
                    let r = run_sim(seed + h * 13, kind, 256, h, auto, done_ms, None);
                    wrong += usize::from(r.wrong > 0);
                    silent_short += usize::from(r.silent_short);
                    short += usize::from(r.pic_rows + 2 < r.orig_rows);
                    lost += r.lost_times;
                }
                println!(
                    "h={h:4} {kind:?} auto={auto:5} ({count} pages): wrong={wrong} silent_short={silent_short} short={short} lost={lost}"
                );
            }
        }
        // Window shrink/move sweep at this height.
        let (mut bad_move, mut wrong_move) = (0, 0);
        for seed in 0..count {
            let shrink = seed % 2 == 0;
            let delta = if shrink { -60 } else { 60 };
            let r = run_sim(
                seed + h * 17,
                Kind::ScrollAnchored,
                256,
                h,
                true,
                950,
                Some((2000, delta, shrink)),
            );
            if r.end != End::Early(Why::Changed) || r.says != Some(CHANGED) {
                bad_move += 1;
            }
            if r.wrong > 0 {
                wrong_move += 1;
            }
        }
        println!("h={h:4} WindowMoveResize ({count} pages): bad_end={bad_move} wrong={wrong_move}");
    }
}
