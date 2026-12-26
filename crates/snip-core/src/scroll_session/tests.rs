//! The session's loop against a made-up page: a tall picture with a different pattern in
//! every row, shown through a window that reports its position as a real part does. Time is
//! a fake clock, so nothing here sleeps.

use std::cell::Cell;
use std::rc::Rc;

use super::*;

const W: usize = 48;
const H: usize = 300;

/// A page of `total` rows, each unlike every other.
fn rows(total: usize) -> Vec<Vec<u8>> {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    (0..total)
        .map(|_| {
            (0..W * 4)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed >> 24) as u8
                })
                .collect()
        })
        .collect()
}

struct GrowBelow {
    trigger: f64,
    delay: Duration,
    since: Option<Instant>,
    extra: Vec<Vec<u8>>,
}

struct Fake {
    now: Rc<Cell<Instant>>,
    rows: Vec<Vec<u8>>,
    position: f64,
    /// A move under way: when it starts, where from, where to, how long it glides.
    moving: Option<(Instant, f64, f64, Duration)>,
    routes: Routes,
    /// How long the call that times the exact route takes, from the start of the run.
    percent_takes: Duration,
    /// When that call returns.
    timed: Instant,
    per_notch: f64,
    deny: bool,
    plans: Vec<(Duration, Plan)>,
    /// The user's own scrolling: when, and by how much.
    user: Vec<(Instant, f64)>,
    start: Instant,
    /// The window paints a new position this long after the report shows it.
    paint_lag: Duration,
    /// When the position last changed, and what it was before.
    changed: Option<(Instant, f64)>,
    /// From here on no report is answered in time.
    silent_from: Option<Instant>,
    /// From here on reading the page panics.
    breaks_from: Option<Instant>,
    /// From here on the part is gone.
    gone_from: Option<Instant>,
    /// Rows of the page a picture takes (columns 8 to 40), reported as an image.
    images: Vec<(usize, usize)>,
    /// Another program's window lies over frame rows 255 to 295 for this long: from
    /// `cover_since` when a test sets that, else from the moment the first frame at the
    /// bottom is taken.
    cover_at_end: Option<Duration>,
    /// When it comes (or came).
    cover_since: Option<Instant>,
    /// Frames taken with it in them.
    covered_frames: usize,
    /// Something on the page never stands still (and nothing says that it is a picture).
    restless: bool,
    /// The user holds Ctrl from the first to the second moment.
    ctrl: Option<(Instant, Instant)>,
    /// The step (counted from 1) that stalls, and for how long.
    stall: Option<(usize, Duration)>,
    /// While a step stalls: until when, what the report says, and what the window shows.
    stalled: Option<(Instant, f64, f64)>,
    /// No report is answered in time from the first to the second moment.
    silent: Option<(Instant, Instant)>,
    /// The report stands one row short of the end for this long, the window at the end.
    late_end: Duration,
    /// At `Instant`, the part's rectangle on screen changes to `Rect` (moved, shrunk or grown).
    rect_shift: Option<(Instant, Rect)>,
    /// Rows `a..b` start as a flat grey placeholder (not reported as `media`) and reveal the
    /// true page pixels at `Instant` (after the view has already been joined).
    late_load: Vec<(Instant, usize, usize)>,
    /// At `Instant`, `h` rows are inserted at the top of the page (above the view) and the
    /// browser scroll-anchors `position` by `+h`.
    anchor_insert: Option<(Instant, usize)>,
    /// Once `position >= trigger` for `delay`, appends `extra` rows strictly below the
    /// current page (same position, same pixels in view, longer extent).
    grow_below: Option<GrowBelow>,
    /// At `Instant`, inserts `h` rows inside the page at `at_row` (changing pixels in view
    /// and growing `extent`, without moving `position`).
    insert_inside: Option<(Instant, usize, usize)>,
}

impl Fake {
    fn new(total: usize, now: &Rc<Cell<Instant>>, percent_ms: u64) -> Fake {
        Fake {
            now: Rc::clone(now),
            rows: rows(total),
            position: 0.0,
            moving: None,
            // A part with a fast exact route is one that takes no wheel messages: only
            // there is the exact route timed and used. Every other part is moved by wheel
            // messages and never timed.
            routes: Routes {
                percent: if percent_ms > 150 {
                    Percent::NotTimed
                } else {
                    Percent::Trying
                },
                wheel_message: percent_ms > 150,
                wheel_input: false,
            },
            percent_takes: Duration::from_millis(percent_ms),
            timed: now.get() + Duration::from_millis(percent_ms),
            per_notch: 133.0,
            deny: false,
            plans: Vec::new(),
            user: Vec::new(),
            start: now.get(),
            paint_lag: Duration::ZERO,
            changed: None,
            silent_from: None,
            breaks_from: None,
            gone_from: None,
            images: Vec::new(),
            cover_at_end: None,
            cover_since: None,
            covered_frames: 0,
            restless: false,
            ctrl: None,
            stall: None,
            stalled: None,
            silent: None,
            late_end: Duration::ZERO,
            rect_shift: None,
            late_load: Vec::new(),
            anchor_insert: None,
            grow_below: None,
            insert_inside: None,
        }
    }

    /// A picture of one flat colour over rows `a..b` of the page.
    fn solid(&mut self, a: usize, b: usize) {
        for row in &mut self.rows[a..b] {
            row[8 * 4..40 * 4].fill(77);
        }
        self.images.push((a, b));
    }

    /// The other program's window is over the part now.
    fn cover_on(&self) -> bool {
        self.cover_at_end
            .zip(self.cover_since)
            .is_some_and(|(stays, since)| (since..since + stays).contains(&self.now.get()))
    }

    fn extent(&self) -> f64 {
        (self.rows.len() - H) as f64
    }

    fn pass(&self, ms: u64) {
        self.now.set(self.now.get() + Duration::from_millis(ms));
    }

    fn settle(&mut self) {
        let now = self.now.get();
        if let Some((at, add)) = self.anchor_insert
            && now >= at
        {
            self.anchor_insert = None;
            let mut extra = rows(add);
            extra.append(&mut self.rows);
            self.rows = extra;
            self.position += add as f64;
            if let Some((t, from, to, glide)) = &mut self.moving {
                let _ = t;
                *from += add as f64;
                *to += add as f64;
                let _ = glide;
            }
        }
        if let Some(g) = self.grow_below.as_mut()
            && self.position >= g.trigger
            && now.duration_since(*g.since.get_or_insert(now)) >= g.delay
            && let Some(g) = self.grow_below.take()
        {
            self.rows.extend(g.extra);
        }
        if let Some((at, at_row, add)) = self.insert_inside
            && now >= at
        {
            self.insert_inside = None;
            let mut extra = rows(add);
            let tail = self.rows.split_off(at_row.min(self.rows.len()));
            self.rows.append(&mut extra);
            self.rows.extend(tail);
        }
        let before = self.position;
        while self.user.first().is_some_and(|u| u.0 <= now) {
            let (_, by) = self.user.remove(0);
            self.position = (self.position + by).clamp(0.0, self.extent());
        }
        if let Some((at, from, to, glide)) = self.moving
            && now >= at
        {
            let done = now.duration_since(at);
            if done >= glide {
                self.position = to;
                self.moving = None;
            } else {
                let share = done.as_secs_f64() / glide.as_secs_f64();
                self.position = (from + (to - from) * share).round();
            }
        }
        if self.position != before {
            self.changed = Some((now, before));
        }
    }

    fn expected(&self, height: usize) -> Vec<u8> {
        self.rows[..height].concat()
    }
}

impl Page for Fake {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        self.pass(3);
        let now = self.now.get();
        if self.silent_from.is_some_and(|t| now >= t)
            || self.silent.is_some_and(|(a, b)| (a..b).contains(&now))
        {
            return Err(ReportError::TimedOut);
        }
        if self.breaks_from.is_some_and(|t| self.now.get() >= t) {
            std::panic::panic_any("the made-up page broke, as the test asked");
        }
        if self.gone_from.is_some_and(|t| self.now.get() >= t) {
            return Err(ReportError::Gone);
        }
        self.settle();
        let total = self.rows.len() as f64;
        let said = self
            .stalled
            .filter(|s| self.now.get() < s.0)
            .map_or(self.position, |s| s.1);
        let late = self.position >= self.extent()
            && self
                .changed
                .is_some_and(|(at, _)| self.now.get() < at + self.late_end);
        let said = if late { said - 1.0 } else { said };
        let crop = self.crop();
        let report_rect = match self.rect_shift {
            Some((at, rect)) if now >= at => rect,
            _ => crop,
        };
        let top = said as i32;
        let parts = self
            .images
            .iter()
            .enumerate()
            .map(|(i, (a, b))| snip_capture::scroll_report::ReportPart {
                id: 10 + i as u64,
                rect: Rect {
                    left: report_rect.left + 8,
                    right: report_rect.left + 40,
                    top: report_rect.top + *a as i32 - top,
                    bottom: report_rect.top + *b as i32 - top,
                },
                media: true,
                control: 50_006,
            })
            .filter(|part| part.rect.intersect(&report_rect).is_some())
            .collect();
        let view_h = f64::from(report_rect.height());
        let extent = (self.rows.len() as f64 - view_h).max(1.0);
        Ok(ScrollReport {
            owner: 1,
            rect: report_rect,
            percent: (said / extent * 100.0).clamp(0.0, 100.0),
            view: (view_h / total * 100.0).clamp(0.01, 99.99),
            parts,
            truncated: false,
        })
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        self.pass(8);
        self.settle();
        // Until the window has painted the new position it still shows the old one.
        let painted = match self.changed {
            Some((at, old)) if self.now.get() < at + self.paint_lag => old,
            _ => self.position,
        };
        let painted = self
            .stalled
            .filter(|s| self.now.get() < s.0)
            .map_or(painted, |s| s.2);
        let top = painted as usize;
        let mut frame = self.rows[top..top + H].concat();
        // Pictures not yet loaded show flat grey over columns 4..44.
        let now = self.now.get();
        for &(at, a, b) in &self.late_load {
            if now < at {
                for row in a.max(top)..b.min(top + H) {
                    let y = row - top;
                    for px in frame[y * W * 4 + 4 * 4..y * W * 4 + 44 * 4]
                        .as_chunks_mut::<4>()
                        .0
                    {
                        *px = [0x27, 0x27, 0x27, 0xff];
                    }
                }
            }
        }
        // If the window moved or shrank, rows of the fixed crop outside the window show
        // foreign screen pixels (desktop / another window).
        if let Some((at, rect)) = self.rect_shift
            && now >= at
        {
            let crop = self.crop();
            let mut screen = vec![0u8; W * H * 4];
            for y in 0..H {
                let sy = crop.top + y as i32;
                let dst = &mut screen[y * W * 4..(y + 1) * W * 4];
                if sy >= rect.top && sy < rect.bottom {
                    let src_row = (sy - rect.top) as usize;
                    if top + src_row < self.rows.len() {
                        dst.copy_from_slice(&self.rows[top + src_row]);
                    }
                } else {
                    for px in dst.as_chunks_mut::<4>().0 {
                        *px = [0xde, 0xad, 0xbe, 0xff];
                    }
                }
            }
            frame = screen;
        }
        if self.cover_at_end.is_some()
            && self.cover_since.is_none()
            && self.position >= self.extent()
        {
            self.cover_since = Some(self.now.get());
        }
        if self.restless {
            frame[0] = (self.now.get().duration_since(self.start).as_millis() % 251) as u8;
        }
        if self.cover_on() {
            self.covered_frames += 1;
            for (i, byte) in frame[255 * W * 4..295 * W * 4].iter_mut().enumerate() {
                *byte = (i / 7) as u8;
            }
        }
        Some(frame)
    }

    fn crop(&self) -> Rect {
        Rect {
            left: 100,
            top: 200,
            right: 100 + W as i32,
            bottom: 200 + H as i32,
        }
    }

    fn routes(&mut self) -> Routes {
        if self.routes.percent != Percent::NotTimed && self.now.get() >= self.timed {
            self.routes.percent = Percent::Took(self.percent_takes);
        }
        self.routes
    }

    fn covered(&mut self) -> bool {
        self.cover_on()
    }

    fn scroll(&mut self, report: &ScrollReport, plan: Plan) -> Result<(), MoveError> {
        if self.deny && matches!(plan, Plan::Wheel(_)) {
            return Err(MoveError::Denied);
        }
        let now = self.now.get();
        if matches!(plan, Plan::Wheel(_))
            && self
                .ctrl
                .is_some_and(|(from, to)| (from..to).contains(&now))
        {
            return Err(MoveError::KeyHeld);
        }
        self.plans.push((now.duration_since(self.start), plan));
        let from = report.position().unwrap_or(self.position);
        self.moving = Some(match plan {
            // Exact, at once (a moment for the provider).
            Plan::Percent(target) => (
                now + Duration::from_millis(15),
                from,
                target.clamp(0.0, self.extent()),
                Duration::ZERO,
            ),
            // Animated, by whole notches.
            Plan::Wheel(n) => (
                now + Duration::from_millis(15),
                from,
                (from + f64::from(n) * self.per_notch).clamp(0.0, self.extent()),
                Duration::from_millis(200),
            ),
        });
        if let Some((step, stays)) = self.stall
            && self.plans.len() == step
            && let Some((_, from, to, _)) = self.moving
        {
            // The report stands just inside the step, the window shows the page further
            // on, and both stay so until the rest of the step comes at once.
            let until = now + stays;
            self.moving = Some((until, from, to, Duration::ZERO));
            self.stalled = Some((until, from + 20.0, from + 90.0));
        }
        Ok(())
    }
}

/// The fake clock, and what the bar says when.
struct Fixed {
    now: Rc<Cell<Instant>>,
    script: Vec<(Instant, Control)>,
}

impl Clock for Fixed {
    fn now(&self) -> Instant {
        self.now.get()
    }

    fn wait(&mut self, d: Duration, _: &Receiver<Control>) -> Option<Control> {
        self.now.set(self.now.get() + d);
        if self.script.first().is_some_and(|s| s.0 <= self.now.get()) {
            return Some(self.script.remove(0).1);
        }
        None
    }
}

struct Ran {
    /// The last place told for the preview rail: where the picture begins, the view's top
    /// and the page's height.
    place: (u32, u32, u32),
    outcome: Outcome,
    events: Vec<String>,
    modes: Vec<Mode>,
    took: Duration,
}

fn go(page: &mut Fake, script: &[(u64, Control)], auto: bool, max_height: u32) -> Ran {
    let start = page.now.get();
    let mut clock = Fixed {
        now: Rc::clone(&page.now),
        script: script
            .iter()
            .map(|(ms, c)| (start + Duration::from_millis(*ms), *c))
            .collect(),
    };
    let (_tx, rx) = channel();
    let (mut events, mut modes) = (Vec::new(), Vec::new());
    let mut place = (0, 0, 0);
    let outcome = run(
        page,
        &mut clock,
        &rx,
        Options { auto, max_height },
        &mut |e| match e {
            ScrollEvent::Say(line) => events.push(line.to_string()),
            ScrollEvent::Progress {
                mode,
                from,
                top,
                total,
                ..
            } => {
                place = (from, top, total);
                if modes.last() != Some(&mode) {
                    modes.push(mode);
                }
            }
            ScrollEvent::Started { .. } | ScrollEvent::Ended(_) => {}
        },
    );
    Ran {
        place,
        outcome,
        events,
        modes,
        took: page.now.get().duration_since(start),
    }
}

fn clock() -> Rc<Cell<Instant>> {
    Rc::new(Cell::new(Instant::now()))
}

/// Facet scrolls to the bottom with exact moves: the picture is the page, row for row.
#[test]
fn an_automatic_run_with_exact_moves_gives_the_whole_page() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.end, End::Bottom);
    assert_eq!(ran.outcome.says, None);
    let picture = ran.outcome.picture.expect("a picture");
    assert_eq!((picture.size.w, picture.size.h), (W as u32, 2000));
    assert!(
        picture.bgra == page.expected(2000),
        "rows differ from the page"
    );
    // The exact route was timed before the first move and came back at once: every move
    // is exact.
    assert!(page.plans.iter().all(|p| matches!(p.1, Plan::Percent(_))));
    assert_eq!(ran.modes, [Mode::Auto]);
    // The preview rail's place at the end: the picture began at the page's top, the view
    // is at the bottom, and the page is as tall as it is.
    assert_eq!(ran.place, (0, 2000 - H as u32, 2000));
    // Thirds of a 300 px frame: a step and its settle stay well under a second.
    let steps = page.plans.len() as u32;
    assert!(
        ran.took / steps < Duration::from_millis(700),
        "{:?} per step",
        ran.took / steps
    );
}

/// With the percent route slow (two seconds inside UI Automation), wheel messages move the
/// page: one notch first, then whole notches, and the animated steps still join exactly.
#[test]
fn a_slow_percent_route_falls_back_to_wheel_steps_and_still_gives_the_whole_page() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 2010);
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.end, End::Bottom);
    let picture = ran.outcome.picture.expect("a picture");
    assert_eq!(picture.size.h, 2000);
    assert!(
        picture.bgra == page.expected(2000),
        "rows differ from the page"
    );
    // The exact route had not been timed by the first move (its timing call was held for
    // two seconds): one notch at once, not two seconds later, then whole notches.
    assert_eq!(page.plans[0].1, Plan::Wheel(1));
    assert!(page.plans[0].0 < Duration::from_millis(1000));
    assert!(
        page.plans
            .iter()
            .all(|p| matches!(p.1, Plan::Wheel(n) if n >= 1))
    );
    assert_eq!(
        ran.modes,
        [Mode::Auto],
        "an animated step is not the user's hand"
    );
}

/// The user's own scroll stops Facet's moves at once; what the user scrolls past is joined,
/// and Done keeps it.
#[test]
fn the_users_scroll_takes_over_and_done_keeps_what_was_joined() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    let start = now.get();
    let at = |ms| start + Duration::from_millis(ms);
    page.user = vec![(at(2000), 90.0), (at(3000), 120.0), (at(4000), 60.0)];
    let ran = go(
        &mut page,
        &[(1500, Control::UserScrolled), (6000, Control::Done)],
        true,
        30_000,
    );
    assert_eq!(ran.outcome.end, End::Done);
    assert_eq!(ran.modes, [Mode::Auto, Mode::Hand]);
    assert!(
        page.plans.iter().all(|p| p.0 < Duration::from_millis(1500)),
        "Facet moved the page in hand mode"
    );
    let picture = ran.outcome.picture.expect("a picture");
    let height = page.position as usize + H;
    assert_eq!(picture.size.h as usize, height);
    assert!(
        picture.bgra == page.expected(height),
        "rows differ from the page"
    );
}

/// Only the bar's Auto button hands the page back to Facet: it then scrolls on from where
/// the user left it, to the bottom, and the picture is still the page.
#[test]
fn the_auto_button_resumes_facets_scrolling_after_the_user_took_over() {
    let now = clock();
    let mut page = Fake::new(2400, &now, 3);
    let start = now.get();
    page.user = vec![(start + Duration::from_millis(2000), 70.0)];
    let ran = go(
        &mut page,
        &[(1500, Control::UserScrolled), (3500, Control::ToggleAuto)],
        true,
        30_000,
    );
    assert_eq!(ran.outcome.end, End::Bottom);
    assert_eq!(ran.modes, [Mode::Auto, Mode::Hand, Mode::Auto]);
    assert!(
        !page
            .plans
            .iter()
            .any(|p| (Duration::from_millis(1500)..Duration::from_millis(3500)).contains(&p.0)),
        "Facet moved the page while the user had it"
    );
    assert!(
        page.plans
            .iter()
            .any(|p| p.0 >= Duration::from_millis(3500))
    );
    let picture = ran.outcome.picture.expect("a picture");
    assert_eq!(picture.size.h, 2400);
    assert!(
        picture.bgra == page.expected(2400),
        "rows differ from the page"
    );
}

/// The run stops at the maximum height, keeps exactly that much and says so; shortly before
/// it, it says that too.
#[test]
fn the_maximum_height_ends_the_run_with_exactly_that_many_rows() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    let ran = go(&mut page, &[], true, 1000);
    assert_eq!(ran.outcome.end, End::Limit);
    assert_eq!(ran.outcome.says, Some(AT_LIMIT));
    let picture = ran.outcome.picture.expect("a picture");
    assert_eq!(picture.size.h, 1000);
    assert!(
        picture.bgra == page.expected(1000),
        "rows differ from the page"
    );
    assert_eq!(ran.events, [NEAR_LIMIT]);
}

#[test]
fn cancel_throws_the_picture_away() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    let ran = go(&mut page, &[(900, Control::Cancel)], true, 30_000);
    assert_eq!(ran.outcome.end, End::Cancelled);
    assert!(ran.outcome.picture.is_none());
    assert_eq!(ran.outcome.says, None);
}

/// A window that takes no messages from Facet (it runs as administrator), where the exact
/// route is slow: the wheel is refused, the run says so and goes on by hand, and Done keeps
/// what the user scrolled past.
#[test]
fn a_part_facet_may_not_move_goes_on_by_hand() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 2010);
    page.deny = true;
    page.user = vec![(now.get() + Duration::from_millis(3000), 120.0)];
    let ran = go(&mut page, &[(6000, Control::Done)], true, 30_000);
    assert_eq!(ran.events, [ADMIN]);
    assert_eq!(ran.modes, [Mode::Auto, Mode::Hand]);
    assert_eq!(ran.outcome.end, End::Done);
    assert!(page.plans.is_empty(), "no move of Facet's reached the page");
    let picture = ran.outcome.picture.expect("the joined part");
    let height = page.position as usize + H;
    assert!(height > H);
    assert_eq!(picture.size.h as usize, height);
    assert!(picture.bgra == page.expected(height));
}

#[test]
fn the_crop_is_the_part_inside_the_zone_without_its_scroll_bar() {
    let part = Rect {
        left: 0,
        top: 100,
        right: 1264,
        bottom: 992,
    };
    let window = Rect {
        left: -8,
        top: 0,
        right: 1272,
        bottom: 1000,
    };
    // The whole window picked: the part, less 17 px of scroll bar at 100%.
    assert_eq!(
        crop_for(part, window, 100),
        Some(Rect {
            right: 1247,
            ..part
        })
    );
    // 26 px at 150%.
    assert_eq!(crop_for(part, window, 150).map(|r| r.right), Some(1238));
    // A rectangle drawn inside the part is kept as drawn.
    let drawn = Rect {
        left: 200,
        top: 300,
        right: 900,
        bottom: 800,
    };
    assert_eq!(crop_for(part, drawn, 100), Some(drawn));
    // Too small to scroll, or beside the part.
    assert_eq!(
        crop_for(
            part,
            Rect {
                bottom: 340,
                ..drawn
            },
            100
        ),
        None
    );
    assert_eq!(crop_for(part, drawn.translate(2000, 0), 100), None);
    // A part that reaches past the monitor's right edge, the zone cut to the monitor: what
    // shows of it is taken, and nothing is cut off for a scroll bar that is out of sight.
    let monitor = Rect {
        left: 0,
        top: 0,
        right: 1000,
        bottom: 1080,
    };
    assert_eq!(
        window
            .intersect(&monitor)
            .and_then(|zone| crop_for(part, zone, 100)),
        Some(Rect {
            right: 1000,
            ..part
        })
    );
}

/// A window that paints a new position a moment after its report shows it: the frame that
/// still shows the old picture is never joined, and the picture is the page all the same.
#[test]
fn a_page_that_paints_after_its_report_is_not_joined_early() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    page.paint_lag = Duration::from_millis(180);
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.end, End::Bottom);
    let picture = ran.outcome.picture.expect("a picture");
    assert_eq!(picture.size.h, 2000);
    assert!(
        picture.bgra == page.expected(2000),
        "rows differ from the page"
    );
}

/// An app that stops answering reports in time (tried twice): the run ends with the part
/// joined so far and says so.
#[test]
fn an_app_that_answers_too_slowly_ends_the_run_with_the_joined_part() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    page.silent_from = Some(now.get() + Duration::from_millis(2500));
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.says, Some(TOO_SLOW));
    let picture = ran.outcome.picture.expect("the joined part");
    let height = picture.size.h as usize;
    assert!(height > H && height < 3000, "{height}");
    assert!(
        picture.bgra == page.expected(height),
        "rows differ from the page"
    );
}

/// The same before anything was joined: nothing is kept.
#[test]
fn an_app_that_never_answers_in_time_keeps_nothing() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    page.silent_from = Some(now.get());
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.says, Some(TOO_SLOW_NOTHING));
    assert!(ran.outcome.picture.is_none());
}

/// Windows locked or the screen changed in the middle of a run: it ends as Done does, with
/// the part joined so far, and says why.
#[test]
fn a_lock_or_a_changed_screen_ends_the_run_with_the_joined_part_and_says_so() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    let ran = go(&mut page, &[(2500, Control::Halt)], true, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    assert_eq!(ran.outcome.says, Some(HALTED));
    let picture = ran.outcome.picture.expect("the joined part");
    let height = picture.size.h as usize;
    assert!(height > H && height < 3000, "{height}");
    assert!(
        picture.bgra == page.expected(height),
        "rows differ from the page"
    );
}

/// A panic inside the run (here the page's own read) still gives an end: nothing is kept
/// and one line says so. Without it the App would wait for the end for good.
#[test]
fn a_panic_in_the_run_still_ends_it_with_nothing_kept() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    page.breaks_from = Some(now.get() + Duration::from_millis(1500));
    let outcome = guarded(|| go(&mut page, &[], true, 30_000).outcome);
    assert_eq!(outcome.says, Some(FAILED));
    assert!(outcome.picture.is_none());
}

// ---------------------------------------------------------------------------------------
// The independent review of 9d8e729f (`scroll-review.md`): its proofs, kept as tests.

/// When the first wheel step of a run with a slow exact route is sent, in ms from the start.
fn first_wheel_step_at() -> u64 {
    let now = clock();
    let mut dry = Fake::new(20_000, &now, 2010);
    go(&mut dry, &[(3000, Control::Cancel)], true, 30_000);
    dry.plans[0].0.as_millis() as u64
}

fn picture_of(ran: Ran, page: &Fake) -> usize {
    let picture = ran.outcome.picture.expect("a picture");
    let height = picture.size.h as usize;
    assert!(
        picture.bgra == page.expected(height),
        "rows differ from the page"
    );
    height
}

/// F3. Auto pressed after the page has rested by hand, however long: Facet carries on. The
/// wait for a still picture counted from the last time the page had moved, so after two
/// and a quarter seconds of rest the run ended with "the page kept moving".
#[test]
fn auto_after_a_pause_of_any_length_carries_on() {
    for idle in [1000, 2000, 2500, 5000] {
        let now = clock();
        let mut page = Fake::new(20_000, &now, 3);
        page.user = vec![(now.get() + Duration::from_millis(3010), 60.0)];
        let ran = go(
            &mut page,
            &[
                (3000, Control::UserScrolled),
                (3010 + idle, Control::ToggleAuto),
                (3010 + idle + 4000, Control::Done),
            ],
            true,
            30_000,
        );
        assert_eq!(
            ran.outcome.end,
            End::Done,
            "Auto {idle} ms after the scroll"
        );
        assert_eq!(ran.outcome.says, None, "Auto {idle} ms after the scroll");
        assert_eq!(ran.modes, [Mode::Auto, Mode::Hand, Mode::Auto]);
        // Four more seconds of Facet's steps were joined after the button.
        let height = picture_of(ran, &page);
        assert!(
            height > 3500,
            "{height} rows, Auto {idle} ms after the scroll"
        );
    }
}

/// F10. Another program's window comes over the last rows as they come into view (a
/// notification): the frame it got into is not looked at, the run waits for it to go, and
/// the picture is the page.
#[test]
fn a_window_over_the_last_step_is_waited_out_and_never_in_the_picture() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    page.cover_at_end = Some(Duration::from_millis(600));
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.end, End::Bottom);
    assert_eq!(ran.outcome.says, None);
    assert!(ran.events.is_empty(), "{:?}", ran.events);
    assert!(
        page.covered_frames > 0,
        "the window never got into a frame: nothing proven"
    );
    assert_eq!(picture_of(ran, &page), 2000);
}

/// A window that stays over the part: the run says what it waits for, then ends with the
/// part joined before it and says that.
#[test]
fn a_window_that_stays_over_the_part_ends_the_run_with_what_it_has() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    page.cover_at_end = Some(Duration::from_secs(600));
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.end, End::Early(Why::Covered));
    assert_eq!(ran.outcome.says, Some(COVERED));
    assert_eq!(ran.events, [COVER_WAITING]);
    let height = picture_of(ran, &page);
    assert!((H..2000).contains(&height), "{height}");
}

/// F5. With wheel steps the user moves the page just after a notch has landed and before
/// it was measured, then hands the page back. What was left of the notch used to be taken
/// for its size (130 px back: forty notches at once).
#[test]
fn the_users_own_scroll_never_sets_the_size_of_a_notch() {
    let sent = first_wheel_step_at();
    for by in [-130.0, -100.0, 60.0] {
        let now = clock();
        let mut page = Fake::new(20_000, &now, 2010);
        page.user = vec![(now.get() + Duration::from_millis(sent + 330), by)];
        let ran = go(
            &mut page,
            &[
                (sent + 325, Control::UserScrolled),
                (sent + 1500, Control::ToggleAuto),
                (sent + 9000, Control::Done),
            ],
            true,
            30_000,
        );
        assert_eq!(ran.outcome.end, End::Done, "the user moved {by}");
        assert!(
            page.plans
                .iter()
                .all(|p| matches!(p.1, Plan::Wheel(n) if n.abs() <= 3)),
            "the user moved {by}: {:?}",
            page.plans
        );
        assert!(!ran.events.iter().any(|line| line == NO_ROUTE));
        assert!(picture_of(ran, &page) > 2 * H, "the user moved {by}");
    }
}

/// F5, F6. The user takes the page while a notch is still under way, scrolls back up or
/// too far down and back, and hands it back: Facet carries on either way.
#[test]
fn taking_over_during_a_wheel_step_and_handing_back_carries_on() {
    let sent = first_wheel_step_at();
    for by in [-130.0, 400.0] {
        let now = clock();
        let mut page = Fake::new(20_000, &now, 2010);
        let at = |ms: u64| now.get() + Duration::from_millis(ms);
        page.user = vec![(at(sent + 225), by)];
        if by > 0.0 {
            // Too far; back to where it lines up again.
            page.user.push((at(sent + 1500), -300.0));
        }
        let ran = go(
            &mut page,
            &[
                (sent + 222, Control::UserScrolled),
                (
                    sent + if by > 0.0 { 2900 } else { 1800 },
                    Control::ToggleAuto,
                ),
                (sent + 9000, Control::Done),
            ],
            true,
            30_000,
        );
        assert_eq!(ran.outcome.end, End::Done, "the user moved {by}");
        assert!(!ran.events.iter().any(|line| line == NO_ROUTE));
        assert!(picture_of(ran, &page) > 2 * H, "the user moved {by}");
    }
}

/// F6, F7. The user looks more than a screen away and presses Auto: Facet goes back to the
/// last joined part and carries on from there (the step back used to be refused for being
/// longer than a frame). Further down the place is lost until someone goes back, and the
/// bar says so; further up nothing is lost and nothing is said.
#[test]
fn auto_from_more_than_a_screen_away_goes_back_to_the_last_joined_part() {
    for by in [700.0, -700.0] {
        let now = clock();
        let mut page = Fake::new(20_000, &now, 3);
        // After the step that was under way has landed and been joined by hand.
        page.user = vec![(now.get() + Duration::from_millis(5500), by)];
        let ran = go(
            &mut page,
            &[
                (5000, Control::UserScrolled),
                (7000, Control::ToggleAuto),
                (12_000, Control::Done),
            ],
            true,
            30_000,
        );
        assert_eq!(ran.outcome.end, End::Done, "after {by}");
        assert_eq!(ran.outcome.says, None, "after {by}");
        assert_eq!(
            ran.events.iter().any(|line| line == HAND_LOST),
            by > 0.0,
            "after {by}: {:?}",
            ran.events
        );
        assert_eq!(ran.modes.contains(&Mode::Waiting), by > 0.0, "after {by}");
        assert!(picture_of(ran, &page) > 4500, "after {by}");
    }
}

/// F6, F7 with wheel steps: the user looks a little further up and presses Auto. Whole
/// notches coming back down stop short of the last joined part, which used to count as
/// lost; now the next notch passes it and joins.
#[test]
fn auto_from_above_with_wheel_steps_carries_on() {
    for by in [-60.0, -200.0] {
        let now = clock();
        let mut page = Fake::new(20_000, &now, 2010);
        page.user = vec![(now.get() + Duration::from_millis(6500), by)];
        let ran = go(
            &mut page,
            &[
                (6000, Control::UserScrolled),
                (7200, Control::ToggleAuto),
                (15_000, Control::Done),
            ],
            true,
            30_000,
        );
        assert_eq!(ran.outcome.end, End::Done, "after {by}");
        assert!(ran.events.is_empty(), "after {by}: {:?}", ran.events);
        assert_eq!(ran.modes, [Mode::Auto, Mode::Hand, Mode::Auto]);
        assert!(picture_of(ran, &page) > 2500, "after {by}");
    }
}

/// F7. Scrolling up by hand, a little or far, is not "lost": nothing is said, the bar
/// stays on "by hand", and the picture keeps what it had.
#[test]
fn scrolling_up_by_hand_is_never_lost() {
    for by in [-40.0, -200.0, -700.0] {
        let now = clock();
        let mut page = Fake::new(20_000, &now, 3);
        // After the step that was under way has landed and been joined by hand.
        page.user = vec![(now.get() + Duration::from_millis(3500), by)];
        let ran = go(
            &mut page,
            &[(3000, Control::UserScrolled), (6000, Control::Done)],
            true,
            30_000,
        );
        assert_eq!(ran.outcome.end, End::Done, "{by} px");
        assert!(ran.events.is_empty(), "{by} px: {:?}", ran.events);
        assert_eq!(ran.modes, [Mode::Auto, Mode::Hand], "{by} px");
        assert!(picture_of(ran, &page) > 1000, "{by} px");
    }
}

/// With the exact route held for two seconds inside UI Automation, nothing Facet asked for
/// lands after the user has taken the page: the route is timed with a request that moves
/// nothing, and no real move is made ahead of its answer.
#[test]
fn nothing_facet_asked_for_moves_the_page_after_the_user_took_it() {
    let now = clock();
    let mut page = Fake::new(20_000, &now, 2010);
    let at = |ms: u64| now.get() + Duration::from_millis(ms);
    page.user = vec![(at(1300), 100.0), (at(2600), 100.0)];
    let ran = go(
        &mut page,
        &[(690, Control::UserScrolled), (5000, Control::Done)],
        true,
        30_000,
    );
    assert_eq!(ran.outcome.end, End::Done);
    assert!(
        page.plans
            .iter()
            .all(|p| p.0 < Duration::from_millis(690) && matches!(p.1, Plan::Wheel(_))),
        "{:?}",
        page.plans
    );
    // The page is where the user's two scrolls left it, and all of that is in the picture.
    let height = page.position as usize + H;
    assert_eq!(picture_of(ran, &page), height);
}

/// A part that can no longer be read (its window closed) says that, not that the page
/// changed, and keeps what was joined.
#[test]
fn a_part_that_can_no_longer_be_read_says_so_and_keeps_the_joined_part() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    page.gone_from = Some(now.get() + Duration::from_millis(2500));
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.says, Some(GONE));
    let height = picture_of(ran, &page);
    assert!(height > H && height < 3000, "{height}");
}

/// Wheel messages are aimed at the part's own scroll bar first (nothing else scrolls
/// there), then at the middle of the pick. In the middle of a page a scrolling box of its
/// own took the notches and the page stood still (seen with Edge, r1222).
#[test]
fn wheel_messages_go_to_the_parts_scroll_bar_first() {
    let part = Rect {
        left: 8,
        top: 76,
        right: 1272,
        bottom: 892,
    };
    let middle = Point { x: 640, y: 446 };
    assert_eq!(
        wheel_points(part, middle, 100),
        [Point { x: 1264, y: 446 }, middle]
    );
    // 26 px of scroll bar at 150%.
    assert_eq!(
        wheel_points(part, middle, 150)[0],
        Point { x: 1259, y: 446 }
    );
    // A pick whose middle lies above the part: the first place stays on the part.
    let above = Point { x: 640, y: 10 };
    assert_eq!(wheel_points(part, above, 100)[0], Point { x: 1264, y: 76 });
}

// ---------------------------------------------------------------------------------------
// The second look at 65bd11fb (`scroll-review.md`, top): its proofs, kept as tests.

/// S2. A notification that comes at any moment of an automatic run and stays 1.5, 3 or 5
/// seconds never ends the run, on either route: the time it hides the part is no time of
/// the page's. (Before: after 3 s and more, a quarter of the runs on the exact route and a
/// seventh on the wheel route ended with "The page kept moving", on a page that stood
/// still.)
#[test]
fn a_window_over_the_part_at_any_moment_never_ends_the_run() {
    for route in [3, 2010] {
        for stays in [1500, 3000, 5000] {
            for comes in (0..3000).step_by(40) {
                let now = clock();
                let mut page = Fake::new(3000, &now, route);
                page.cover_since = Some(now.get() + Duration::from_millis(comes));
                page.cover_at_end = Some(Duration::from_millis(stays));
                let ran = go(&mut page, &[], true, 30_000);
                let case = format!("route {route}, a window from {comes} ms for {stays} ms");
                assert_eq!(ran.outcome.end, End::Bottom, "{case}");
                assert_eq!(ran.outcome.says, None, "{case}");
                assert_eq!(picture_of(ran, &page), 3000, "{case}");
            }
        }
    }
}

/// S3. With wheel steps the user goes far down, before or after a notch's size is known,
/// and presses Auto: Facet goes back in as many moves as it takes (one notch at a time
/// while the size is unknown, forty at most in one move) and carries on. It used to send
/// one move back and end with "Couldn't line up the next part".
#[test]
fn auto_from_far_below_with_wheel_steps_goes_back_in_as_many_moves_as_it_takes() {
    let sent = first_wheel_step_at();
    for (over, by) in [(sent + 325, 2000.0), (6000, 2000.0), (6000, 7000.0)] {
        let now = clock();
        let mut page = Fake::new(20_000, &now, 2010);
        page.user = vec![(now.get() + Duration::from_millis(over + 500), by)];
        let ran = go(
            &mut page,
            &[
                (over, Control::UserScrolled),
                (over + 2500, Control::ToggleAuto),
                (over + 40_000, Control::Done),
            ],
            true,
            30_000,
        );
        let case = format!("{by} px down, taken over at {over} ms");
        assert!(
            matches!(ran.outcome.end, End::Done | End::Bottom),
            "{case}: {:?}",
            ran.outcome.end
        );
        assert_eq!(ran.outcome.says, None, "{case}");
        // Lost while the user was too far down, and back to Facet scrolling after that.
        assert_eq!(
            ran.modes.last(),
            Some(&Mode::Auto),
            "{case}: {:?}",
            ran.modes
        );
        assert!(picture_of(ran, &page) > 5000, "{case}");
    }
}

/// S4. An app that takes wheel messages and does nothing with them. Facet asks twice, then
/// says that it cannot scroll this part and leaves the page to the user: the run goes on
/// by hand and ends when the user says so. Pressed at the page's end after going there by
/// hand, Auto cannot bring the page back either, and that is not "the bottom": the picture
/// does not reach it. (Before: the run ended with "The page stopped moving", and in the
/// second case as complete, with 300 of 3,000 rows and no line.)
#[test]
fn a_page_that_ignores_wheel_messages_is_handed_to_the_user() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 2010);
    page.per_notch = 0.0;
    let ran = go(&mut page, &[(60_000, Control::Done)], true, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    assert_eq!(ran.events, [NO_ROUTE]);
    assert_eq!(ran.modes, [Mode::Auto, Mode::Hand]);
    assert_eq!(picture_of(ran, &page), H);

    let now = clock();
    let mut page = Fake::new(3000, &now, 2010);
    page.per_notch = 0.0;
    page.user = vec![(now.get() + Duration::from_millis(1200), 5000.0)];
    let ran = go(
        &mut page,
        &[
            (900, Control::UserScrolled),
            (3500, Control::ToggleAuto),
            (60_000, Control::Done),
        ],
        true,
        30_000,
    );
    assert_eq!(
        ran.outcome.end,
        End::Done,
        "not the bottom: the picture ends at 300"
    );
    // Too far down by hand; Facet cannot bring the page back and says so; and the view is
    // still too far down, which the bar says again.
    assert_eq!(ran.events, [HAND_LOST, NO_ROUTE, HAND_LOST]);
    assert_eq!(ran.modes.last(), Some(&Mode::Waiting));
    assert_eq!(picture_of(ran, &page), H);
}

/// By hand a cover never ends the run: the pointer is the user's, and what the page shows
/// under it (a link's address bubble) goes when they move it. The run says what it waits
/// for and waits until the user ends it.
#[test]
fn by_hand_a_cover_is_waited_out_however_long_it_stays() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    page.cover_since = Some(now.get() + Duration::from_millis(1500));
    page.cover_at_end = Some(Duration::from_secs(600));
    let ran = go(
        &mut page,
        &[(1000, Control::UserScrolled), (30_000, Control::Done)],
        true,
        30_000,
    );
    assert_eq!(ran.outcome.end, End::Done);
    assert_eq!(ran.events, [COVER_WAITING]);
    assert_eq!(ran.modes, [Mode::Auto, Mode::Hand]);
    assert!(picture_of(ran, &page) > H);
}

/// A window that lies over the part from the start and stays: nothing is captured, and the
/// line says why.
#[test]
fn a_window_over_the_part_from_the_start_says_why_nothing_was_captured() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    page.cover_since = Some(now.get());
    page.cover_at_end = Some(Duration::from_secs(600));
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.end, End::Early(Why::Covered));
    assert_eq!(ran.outcome.says, Some(COVERED_NOTHING));
    assert!(ran.outcome.picture.is_none());
    assert!(page.plans.is_empty());
}

/// A page on which something never stands still, from the first frame on: every view gets
/// its time and is then joined as it is, to the bottom.
#[test]
fn a_page_that_never_stands_still_is_captured_as_it_is() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    page.restless = true;
    let ran = go(&mut page, &[], true, 30_000);
    assert_eq!(ran.outcome.end, End::Bottom);
    assert_eq!(ran.outcome.says, None);
    assert_eq!(ran.outcome.picture.expect("a picture").size.h, 2000);
}

/// A part taller than the maximum height is not refused: its first screen is the picture,
/// and the run says that the maximum is reached.
#[test]
fn a_part_taller_than_the_maximum_gives_its_first_screen() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    let ran = go(&mut page, &[], true, 200);
    assert_eq!(ran.outcome.end, End::Limit);
    assert_eq!(ran.outcome.says, Some(AT_LIMIT));
    assert_eq!(picture_of(ran, &page), H);
}

/// Done while a picture that just came into view is still blank: what was joined stays,
/// the blank picture too.
#[test]
fn done_while_a_picture_is_blank_keeps_what_was_joined() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    page.solid(500, 550);
    // It shows whole from the third frame (rows 300 to 600), about three quarters of a
    // second in, and is waited for from then.
    let ran = go(&mut page, &[(1500, Control::Done)], true, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    assert_eq!(ran.outcome.says, None);
    assert!(picture_of(ran, &page) >= 550);
}

/// F4. A picture of one flat colour (or one that never loads), in the middle of the page or
/// near its end: it is waited for, then taken as it is, and the run goes on to the bottom
/// with the whole page. It used to end with "kept moving" or "couldn't line up", without
/// the rest of the page.
#[test]
fn a_picture_that_stays_blank_does_not_end_the_run() {
    // The last one first shows whole at the page's very end: no move follows its wait.
    for (a, b) in [(1800, 1850), (1000, 1050), (1960, 1990)] {
        let now = clock();
        let mut page = Fake::new(2000, &now, 3);
        page.solid(a, b);
        let ran = go(&mut page, &[], true, 30_000);
        assert_eq!(ran.outcome.end, End::Bottom, "a blank picture at {a}");
        assert_eq!(ran.outcome.says, None, "a blank picture at {a}");
        assert_eq!(picture_of(ran, &page), 2000, "a blank picture at {a}");
    }
}

/// The line of a run the maximum height ended says that it was reached only when the
/// picture has that many rows; a picture that ends short of it (a view that did not fit
/// any more) says that instead.
#[test]
fn the_limits_line_claims_no_more_than_the_picture_has() {
    assert_eq!(limit_line(30_000, 30_000), AT_LIMIT);
    assert_eq!(limit_line(130, 130), AT_LIMIT);
    assert_eq!(limit_line(107, 130), BEFORE_LIMIT);
    assert_eq!(limit_line(0, 130), BEFORE_LIMIT);
}

/// A picture too large for memory in one piece keeps its first rows instead of nothing.
#[test]
fn a_picture_that_does_not_fit_in_memory_keeps_its_first_rows() {
    let rows: Vec<Box<[u8]>> = (0..100u8).map(|y| vec![y; 8].into_boxed_slice()).collect();
    let all = |v: &mut Vec<u8>, bytes: usize| v.try_reserve_exact(bytes).is_ok();
    let (whole, short) = picture_with(rows.clone(), 2, all);
    assert!(!short);
    assert_eq!(whole.expect("the picture").size.h, 100);
    // Room for sixty rows: a quarter goes from the end until the rest fits (100, 75, 56).
    let (part, short) = picture_with(rows, 2, |v, bytes| bytes <= 60 * 8 && all(v, bytes));
    assert!(short);
    let part = part.expect("the first rows");
    assert_eq!((part.size.w, part.size.h), (2, 56));
    assert!(
        part.bgra
            .chunks(8)
            .enumerate()
            .all(|(y, row)| row.iter().all(|b| *b == y as u8))
    );
    // No room at all: nothing, and that it was for want of memory.
    let one: Vec<Box<[u8]>> = vec![vec![0u8; 8].into_boxed_slice()];
    let (none, short) = picture_with(one, 2, |_, _| false);
    assert!(none.is_none() && short);
}

/// The timing thread looks its part up by the picked point, and Facet's shield takes that
/// point the moment the run has started. A lookup slower than the shield finds the shield
/// and gives no answer, so the start waits for it.
#[test]
fn the_shield_waits_until_the_timing_has_its_part() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let shield = std::sync::Arc::new(AtomicBool::new(false));
    let (tx, timing) = channel();
    let (_open, controls) = channel();
    let up = std::sync::Arc::clone(&shield);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        if !up.load(Ordering::SeqCst) {
            let _ = tx.send(Timing::Found);
            let _ = tx.send(Timing::Took(Duration::from_millis(5)));
        }
    });
    assert!(part_found(&timing, &controls), "nobody ended the run");
    shield.store(true, Ordering::SeqCst);
    assert_eq!(
        timing.recv_timeout(Duration::from_secs(5)),
        Ok(Timing::Took(Duration::from_millis(5))),
        "the timing thread found the shield"
    );
}

/// The wait for the timing thread hears Esc, and a thread that gave up ends it.
#[test]
fn the_wait_for_the_timing_ends_with_esc_or_with_its_thread() {
    let (tx, timing) = channel::<Timing>();
    let (user, controls) = channel();
    user.send(Control::Cancel).unwrap();
    assert!(!part_found(&timing, &controls), "Esc was not heard");
    drop(tx);
    assert!(part_found(&timing, &controls), "the run goes on without it");
}

/// Ctrl held down for something else while Facet scrolls (a browser would zoom the page on
/// the next notch, and one in the page set did): no notch goes out until it is up, however
/// long that takes. The run says what it waits for and goes on by itself.
#[test]
fn a_key_that_changes_the_wheel_is_waited_out_however_long_it_is_held() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 2000);
    let held = now.get() + Duration::from_millis(1500);
    page.ctrl = Some((held, held + Duration::from_secs(20)));
    // Done only for a run that would otherwise wait for the user for ever.
    let ran = go(&mut page, &[(90_000, Control::Done)], true, 30_000);
    assert_eq!(ran.outcome.end, End::Bottom);
    assert_eq!(ran.outcome.says, None);
    assert_eq!(ran.events, [KEY_WAITING]);
    assert_eq!(ran.modes, [Mode::Auto], "the page stays Facet's to scroll");
    assert_eq!(picture_of(ran, &page), 2000);
}

/// A step of Facet's own that stalls part of the way on a busy PC (seen on real Edge, and
/// what ended `cookie` in the page set): the report stands a few pixels into the step, the
/// window shows the page further on, and both hold still for longer than a settled page
/// needs. That frame is no place to join at, and the rest of the step is not the user's
/// doing. The run looks longer and goes on, whether the notch is known yet or not.
#[test]
fn a_step_that_stalls_part_of_the_way_is_waited_for() {
    for step in [1, 2, 6] {
        let now = clock();
        let mut page = Fake::new(2000, &now, 2000);
        page.stall = Some((step, Duration::from_millis(700)));
        // Done only for a run that would otherwise wait for the user for ever.
        let ran = go(&mut page, &[(90_000, Control::Done)], true, 30_000);
        assert_eq!(ran.outcome.end, End::Bottom, "step {step}");
        assert_eq!(
            ran.modes,
            [Mode::Auto],
            "step {step}: nobody took the page over"
        );
        assert!(ran.events.is_empty(), "step {step}: {:?}", ran.events);
        assert_eq!(picture_of(ran, &page), 2000, "step {step}");
    }
}

/// A busy app that answers no report for a while (Edge does that when its process gets no
/// time for half a second) is waited for: the run goes on where it was. One that stays
/// silent still ends it (`an_app_that_answers_too_slowly_ends_the_run_with_the_joined_part`).
#[test]
fn an_app_that_answers_nothing_for_a_moment_is_waited_for() {
    for from in [0, 1500, 1700, 2500] {
        let now = clock();
        let mut page = Fake::new(2000, &now, 2000);
        let at = now.get() + Duration::from_millis(from);
        page.silent = Some((at, at + Duration::from_millis(1200)));
        let ran = go(&mut page, &[(90_000, Control::Done)], true, 30_000);
        assert_eq!(ran.outcome.end, End::Bottom, "silent from {from} ms");
        assert_eq!(ran.modes, [Mode::Auto], "silent from {from} ms");
        assert_eq!(picture_of(ran, &page), 2000, "silent from {from} ms");
    }
}

/// The report reaches the end of the page after the picture has: the frame was joined one
/// row further than the report said, and shows nothing new when the report catches up. It
/// is the right frame for that place, so the run is at the bottom, not unsettled.
#[test]
fn a_report_that_reaches_the_end_after_the_picture_did_ends_at_the_bottom() {
    for late in [600, 2500] {
        let now = clock();
        let mut page = Fake::new(2000, &now, 2000);
        page.late_end = Duration::from_millis(late);
        let ran = go(&mut page, &[(90_000, Control::Done)], true, 30_000);
        assert_eq!(ran.outcome.end, End::Bottom, "{late} ms late");
        assert_eq!(picture_of(ran, &page), 2000, "{late} ms late");
    }
}

/// Finding 3: pictures load in place after a view was joined by hand (not reported as
/// `media`, like YouTube thumbnails or fade-in cards). Resting at the view renews the
/// stitcher's matching reference so the next scroll lines up cleanly without losing the place.
#[test]
fn late_pictures_by_hand_do_not_lose_the_place() {
    let now = clock();
    let start = now.get();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut page = Fake::new(1300, &now, 2010);
    // Large late-loading thumbnails inside each view: still grey when the view settles at
    // ~250 ms, then finish loading ~450 ms after the view stopped.
    page.late_load = vec![
        (at(550), 110, 290),
        (at(1550), 310, 490),
        (at(2550), 510, 690),
        (at(3550), 710, 890),
        (at(4550), 910, 1090),
    ];
    // Hand scrolls 200 px every 1,000 ms (overlap 100 px, almost all of which was grey when
    // the previous view was first joined).
    page.user = vec![
        (at(1000), 200.0),
        (at(2000), 200.0),
        (at(3000), 200.0),
        (at(4000), 200.0),
        (at(5000), 200.0),
    ];
    let ran = go(&mut page, &[(6200, Control::Done)], false, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    assert_eq!(ran.outcome.says, None);
    assert!(
        !ran.events.iter().any(|e| e == HAND_LOST),
        "lost the place on late pictures: {:?}",
        ran.events
    );
    let pic = ran.outcome.picture.expect("a picture");
    assert_eq!(
        pic.size.h, 1300,
        "picture cut short at {} of 1300",
        pic.size.h
    );
}

/// Finding 3: the user scrolls away BEFORE pictures finish loading, gets Lost, then scrolls
/// back to the last joined position (where pictures have now loaded) and carries on.
#[test]
fn late_pictures_after_scrolling_away_recover_when_scrolling_back() {
    let now = clock();
    let start = now.get();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut page = Fake::new(900, &now, 2010);
    // Rows 150..295 of view 0 stay grey until t = 1100 ms, AFTER the user already scrolled
    // away at t = 600 ms.
    page.late_load = vec![(at(1100), 150, 295)];
    page.user = vec![
        // Scroll down 150 px at 600 ms (overlap 150..300 is almost all loaded at 1100 ms ->
        // Lost when pushed at 1200+ ms, or at 1400 ms after loading).
        (at(1200), 150.0),
        // Scroll back to 0 at 2600 ms so the renewed view 0 is seen.
        (at(2600), -150.0),
        // Scroll down again to 150, 350, 600.
        (at(4000), 150.0),
        (at(5200), 200.0),
        (at(6400), 250.0),
    ];
    let ran = go(&mut page, &[(7800, Control::Done)], false, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    let pic = ran.outcome.picture.expect("a picture");
    assert_eq!(
        pic.size.h, 900,
        "stuck after scrolling back: {}",
        pic.size.h
    );
}

/// Finding 3 (scroll anchoring, like reddit): an advert loads above the view while the user
/// rests, shifting both `position` and `extent` by +150 px while the viewport pixels stay the
/// same. Even if the user scrolls again only 150 ms later (before a quiet push would fire),
/// renewing the anchored coordinates keeps the place instead of treating the jump as Lost.
#[test]
fn scroll_anchoring_from_an_advert_above_the_view_keeps_the_place() {
    let now = clock();
    let start = now.get();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut page = Fake::new(1200, &now, 2010);
    // View 0 joins at y = 0, view 1 joins at y = 200 (around t = 1250 ms).
    // At t = 1600 ms, a 150 px advert loads above the view -> position jumps 200 -> 350,
    // extent grows by +150, viewport shows the exact same pixels.
    page.anchor_insert = Some((at(1600), 150));
    page.user = vec![
        (at(900), 200.0),
        // At t = 1750 ms (only 150 ms after the anchor insert, shorter than quiet=250 ms!),
        // user scrolls +200 px from 350 to 550 (350 px past old 200 >= H = 300 if anchoring
        // wasn't tracked!).
        (at(1750), 200.0),
        (at(2950), 200.0),
    ];
    let ran = go(&mut page, &[(4400, Control::Done)], false, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    assert!(
        !ran.events.iter().any(|e| e == HAND_LOST),
        "lost the place after scroll anchoring: {:?}",
        ran.events
    );
    let pic = ran.outcome.picture.expect("a picture");
    // 0..200 + 200..600 + H = 900 rows (from original view 0 through 200+200+200+300).
    assert_eq!(pic.size.h, 900, "got {} rows", pic.size.h);
}

/// Question 5: in Auto mode, if late pictures load at the last joined view right before the
/// next step (making it lose the place and step back to the frontier), renewing the view at
/// the frontier lets Auto recover and reach the bottom instead of stopping early.
#[test]
fn auto_recovers_when_late_pictures_load_at_the_last_view() {
    let now = clock();
    let start = now.get();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut page = Fake::new(1200, &now, 2010);
    // View 0 settles around ~250 ms; at 320 ms (right as Auto moves to step 1), rows 130..295
    // finish loading. Step 1 (at 133) compares against grey view 0 -> Lost -> Auto steps back
    // to 0, renews view 0, and continues to the bottom.
    page.late_load = vec![(at(320), 130, 295)];
    let ran = go(&mut page, &[(60_000, Control::Done)], true, 30_000);
    assert_eq!(
        ran.outcome.end,
        End::Bottom,
        "Auto stopped early: {:?} {:?}",
        ran.outcome.end,
        ran.outcome.says
    );
    let pic = ran.outcome.picture.expect("a picture");
    assert_eq!(pic.size.h, 1200);
}

/// Finding 4: if the window shrinks, grows, or moves during a run (Auto or by hand), the run
/// stops promptly with `CHANGED`, keeps only the clean rows joined before the change, and
/// never leaks foreign pixels into the picture.
#[test]
fn a_window_that_shrinks_or_moves_ends_the_run_cleanly() {
    let base = Rect {
        left: 100,
        top: 200,
        right: 100 + W as i32,
        bottom: 200 + H as i32,
    };
    let cases = [
        (
            "shrink-auto",
            true,
            Rect {
                bottom: base.bottom - 60,
                ..base
            },
        ),
        (
            "move-down-auto",
            true,
            Rect {
                top: base.top + 60,
                bottom: base.bottom + 60,
                ..base
            },
        ),
        (
            "grow-auto",
            true,
            Rect {
                bottom: base.bottom + 60,
                ..base
            },
        ),
        (
            "shrink-hand",
            false,
            Rect {
                bottom: base.bottom - 60,
                ..base
            },
        ),
    ];
    for (name, auto, shifted) in cases {
        let now = clock();
        let start = now.get();
        let mut page = Fake::new(3000, &now, 3);
        page.rect_shift = Some((start + Duration::from_millis(1200), shifted));
        if !auto {
            page.user = vec![
                (start + Duration::from_millis(600), 100.0),
                (start + Duration::from_millis(1800), 100.0),
            ];
        }
        let ran = go(&mut page, &[(15_000, Control::Done)], auto, 30_000);
        assert_eq!(
            ran.outcome.end,
            End::Early(Why::Changed),
            "{name}: expected Early(Changed), got {:?} (took {:?})",
            ran.outcome.end,
            ran.took
        );
        assert_eq!(ran.outcome.says, Some(CHANGED), "{name}");
        assert!(
            ran.took < Duration::from_secs(5),
            "{name}: hung for {:?}",
            ran.took
        );
        let pic = ran.outcome.picture.expect("kept part");
        let h = pic.size.h as usize;
        assert!(
            pic.bgra == page.expected(h),
            "{name}: foreign or wrong rows leaked into picture"
        );
    }
}

/// Finding 5: pressing Done right after a scroll by hand never drops the last part silently:
/// either the just-stopped view finishes joining, or the user is told with `HELD_BACK`.
#[test]
fn done_right_after_a_scroll_never_drops_rows_without_a_word() {
    // Case 1: user scrolls too far (Lost) and presses Done -> rows are missing, must say why.
    let now = clock();
    let start = now.get();
    let mut page = Fake::new(1500, &now, 3);
    page.user = vec![(start + Duration::from_millis(600), 800.0)];
    let ran = go(&mut page, &[(1400, Control::Done)], false, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    let pic = ran.outcome.picture.expect("a picture");
    assert!(pic.size.h < 1100);
    assert!(
        ran.outcome.says.is_some(),
        "dropped rows at Done without telling the user"
    );

    // Case 2: user scrolls 150 px and presses Done only 50 ms later while still settling ->
    // either all 450 rows are joined cleanly, or `says` is Some.
    let now = clock();
    let start = now.get();
    let mut page = Fake::new(1500, &now, 3);
    page.user = vec![(start + Duration::from_millis(600), 150.0)];
    let ran = go(&mut page, &[(650, Control::Done)], false, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    let pic = ran.outcome.picture.expect("a picture");
    assert!(
        pic.size.h == 450 || ran.outcome.says.is_some(),
        "only {} of 450 rows kept at Done with says={:?}",
        pic.size.h,
        ran.outcome.says
    );
}

/// Endless feed in Auto: standing at what was the end of the page while the next batch loads
/// strictly BELOW the view (same position, same pixels, longer extent) must accept the view
/// and keep scrolling to the new bottom instead of ending early with `Why::Lost`.
#[test]
fn auto_continues_when_endless_feed_grows_below_the_view() {
    let now = clock();
    let mut all = rows(1200);
    let extra = all.split_off(600);
    let mut page = Fake::new(600, &now, 2010);
    page.rows = all;
    // Trigger 220 ms after Auto reaches the initial bottom (pos = 300): plain-text Auto joins
    // pos = 300 around ~160 ms and stands in Wait::Bottom when the next batch arrives.
    page.grow_below = Some(GrowBelow {
        trigger: 299.5,
        delay: Duration::from_millis(220),
        since: None,
        extra,
    });
    let ran = go(&mut page, &[(60_000, Control::Done)], true, 30_000);
    assert_eq!(page.rows.len(), 1200, "feed must have grown during the run");
    assert_eq!(
        ran.outcome.end,
        End::Bottom,
        "Auto stopped early when feed grew below: {:?} {:?}",
        ran.outcome.end,
        ran.outcome.says
    );
    assert_eq!(ran.outcome.says, None);
    let pic = ran.outcome.picture.expect("a picture");
    assert_eq!(pic.size.h, 1200, "expected full 1200 rows after growth");
    assert_eq!(pic.bgra, page.expected(1200));
}

/// By hand, returning to the last joined position after a loss when the feed grew strictly
/// BELOW the view (same position, same pixels, longer extent) must clear `Mode::Waiting` on
/// the bar back to `Mode::Hand` and allow carrying on cleanly.
#[test]
fn hand_clears_lost_when_returning_after_feed_grows_below_the_view() {
    // Subcase 1: return to taken.position (0) and stop -> bar must already clear to Mode::Hand.
    let now = clock();
    let start = now.get();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut all = rows(1500);
    let extra = all.split_off(900);
    let mut page = Fake::new(900, &now, 2010);
    page.rows = all;
    page.user = vec![
        // Scroll past H (300) -> Step::Lost (Mode::Waiting).
        (at(800), 450.0),
        // Scroll back to 0.0 after feed grew below the view.
        (at(1800), -450.0),
    ];
    page.grow_below = Some(GrowBelow {
        trigger: 400.0,
        delay: Duration::from_millis(200),
        since: None,
        extra,
    });
    let ran = go(&mut page, &[(3000, Control::Done)], false, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    assert!(
        ran.modes.contains(&Mode::Waiting),
        "expected a loss first: {:?}",
        ran.modes
    );
    assert_eq!(
        ran.modes.last(),
        Some(&Mode::Hand),
        "Mode::Waiting stayed stuck on the bar after returning to the right place: {:?}",
        ran.modes
    );

    // Subcase 2: returning to 0.0 and then scrolling down captures cleanly with no wrong rows.
    let now = clock();
    let start = now.get();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut all = rows(1500);
    let extra = all.split_off(900);
    let mut page = Fake::new(900, &now, 2010);
    page.rows = all;
    page.user = vec![
        (at(800), 450.0),
        (at(1800), -450.0),
        (at(2800), 150.0),
        (at(3800), 150.0),
    ];
    page.grow_below = Some(GrowBelow {
        trigger: 400.0,
        delay: Duration::from_millis(200),
        since: None,
        extra,
    });
    let ran = go(&mut page, &[(5000, Control::Done)], false, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    assert_eq!(ran.outcome.says, None);
    let pic = ran.outcome.picture.expect("a picture");
    assert_eq!(pic.size.h, 600);
    assert_eq!(pic.bgra, page.expected(600));
}

/// Growth INSIDE the view at `taken.position` (pixels changed AND extent changed) must still
/// be refused (`Mode::Waiting` stays active and `stitcher.extent` is never overwritten).
#[test]
fn in_view_growth_at_taken_position_is_still_refused() {
    let now = clock();
    let start = now.get();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut page = Fake::new(900, &now, 2010);
    page.user = vec![
        // Scroll past H (300) -> Step::Lost (Mode::Waiting).
        (at(800), 450.0),
        // Scroll back to 0.0 after a 120 px photo expanded inside view 0 (row 120).
        (at(1800), -450.0),
    ];
    page.insert_inside = Some((at(1200), 120, 120));
    let ran = go(&mut page, &[(3000, Control::Done)], false, 30_000);
    assert_eq!(ran.outcome.end, End::Done);
    assert_eq!(
        ran.modes.last(),
        Some(&Mode::Waiting),
        "in-view growth at taken.position must not clear Mode::Waiting: {:?}",
        ran.modes
    );
}

mod changes;
mod feeds;
mod late;
mod real;
mod vanish;
