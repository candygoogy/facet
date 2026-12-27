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
    /// Once `position >= trigger` for `delay`, appends `extra` rows strictly below the
    /// current page (same position, same pixels in view, longer extent).
    grow_below: Option<GrowBelow>,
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
            grow_below: None,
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
        if let Some(g) = self.grow_below.as_mut()
            && self.position >= g.trigger
            && now.duration_since(*g.since.get_or_insert(now)) >= g.delay
            && let Some(g) = self.grow_below.take()
        {
            self.rows.extend(g.extra);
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
    took: Duration,
}

fn go(page: &mut Fake, script: &[(u64, Control)], max_height: u32) -> Ran {
    let start = page.now.get();
    let mut clock = Fixed {
        now: Rc::clone(&page.now),
        script: script
            .iter()
            .map(|(ms, c)| (start + Duration::from_millis(*ms), *c))
            .collect(),
    };
    let (_tx, rx) = channel();
    let mut events = Vec::new();
    let mut place = (0, 0, 0);
    let outcome = run(
        page,
        &mut clock,
        &rx,
        Options { max_height },
        &mut |e| match e {
            ScrollEvent::Say(line) => events.push(line.to_string()),
            ScrollEvent::Progress {
                from, top, total, ..
            } => {
                place = (from, top, total);
            }
            ScrollEvent::Started { .. } | ScrollEvent::Ended(_) => {}
        },
    );
    Ran {
        place,
        outcome,
        events,
        took: page.now.get().duration_since(start),
    }
}

fn clock() -> Rc<Cell<Instant>> {
    Rc::new(Cell::new(Instant::now()))
}

#[test]
fn a_turn_reported_as_the_picture_grows_prevents_the_next_step() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 2010);
    let mut clock = Fixed {
        now,
        script: Vec::new(),
    };
    let (bar, rx) = channel();
    let outcome = run(
        &mut page,
        &mut clock,
        &rx,
        Options { max_height: 30_000 },
        &mut |event| {
            if let ScrollEvent::Progress { height, .. } = event
                && height > H as u32
            {
                bar.send(Control::UserScrolled).unwrap();
            }
        },
    );
    assert_eq!(outcome.end, End::Early(Why::UserScrolled));
    assert_eq!(outcome.says, Some(USER_SCROLLED));
    assert_eq!(page.plans.len(), 1);
    let picture = outcome.picture.unwrap();
    assert!(picture.size.h > H as u32);
    assert!(picture.bgra == page.expected(picture.size.h as usize));
}

/// Facet scrolls to the bottom with exact moves: the picture is the page, row for row.
#[test]
fn an_automatic_run_with_exact_moves_gives_the_whole_page() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    let ran = go(&mut page, &[], 30_000);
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
    let ran = go(&mut page, &[], 30_000);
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
}

#[test]
fn one_wheel_turn_while_a_step_settles_keeps_only_the_joined_rows() {
    let sent = first_wheel_step_at();
    for after in [20, 150, 300] {
        let now = clock();
        let mut page = Fake::new(20_000, &now, 2010);
        let turn = sent + after;
        let ran = go(&mut page, &[(turn, Control::UserScrolled)], 30_000);
        assert_eq!(ran.outcome.end, End::Early(Why::UserScrolled));
        assert_eq!(ran.outcome.says, Some(USER_SCROLLED));
        assert!(ran.events.is_empty());
        assert_eq!(page.plans.len(), 1);
        assert_eq!(picture_of(ran, &page), H);
    }
}

/// The run stops at the maximum height, keeps exactly that much and says so; shortly before
/// it, it says that too.
#[test]
fn the_maximum_height_ends_the_run_with_exactly_that_many_rows() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    let ran = go(&mut page, &[], 1000);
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
    let ran = go(&mut page, &[(900, Control::Cancel)], 30_000);
    assert_eq!(ran.outcome.end, End::Cancelled);
    assert!(ran.outcome.picture.is_none());
    assert_eq!(ran.outcome.says, None);
}

#[test]
fn a_window_that_refuses_the_wheel_keeps_the_first_view() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 2010);
    page.deny = true;
    let ran = go(&mut page, &[], 30_000);
    assert!(ran.events.is_empty());
    assert_eq!(ran.outcome.says, Some(NO_ROUTE));
    assert_eq!(ran.outcome.end, End::Early(Why::CannotScroll));
    assert!(page.plans.is_empty(), "no move of Facet's reached the page");
    assert_eq!(picture_of(ran, &page), H);
}

/// What is captured is exactly the frame that was shown, and nothing is taken off it: the
/// scroll bar went once already, where the area was listed (taken off twice, at two scales, a
/// frame of 1183 px gave a picture of 1166). Only when not all of it shows any more, the part
/// is listed anew and what is left of the frame is taken.
#[test]
fn the_crop_is_the_frame_as_it_was_shown() {
    let shows = Rect {
        left: 0,
        top: 100,
        right: 1200,
        bottom: 992,
    };
    let same = || -> Option<Rect> { panic!("listed again for nothing") };
    // The part without its bar, at any scale.
    let frame = Rect {
        right: 1183,
        ..shows
    };
    assert_eq!(crop_for(shows, frame, 100, same), Some(frame));
    assert_eq!(crop_for(shows, frame, 150, same), Some(frame));
    // Discord's list of servers, 72 px wide.
    let rail = Rect { right: 72, ..shows };
    assert_eq!(crop_for(shows, rail, 100, same), Some(rail));
    // The user's first try (r1222): a strip lower than one turn of the wheel moves the page.
    let lowest = min_frame_height(100) as i32;
    let strip = |height| Rect {
        bottom: 300 + height,
        top: 300,
        ..frame
    };
    assert_eq!(crop_for(shows, strip(lowest - 1), 100, same), None);
    assert_eq!(
        crop_for(shows, strip(lowest), 100, same),
        Some(strip(lowest))
    );
    // The part became narrower and has another bar at its edge now.
    let less = Rect {
        right: 320,
        ..shows
    };
    let listed = Rect {
        right: 305,
        ..shows
    };
    let crop = |now| crop_for(less, frame, 100, || now);
    assert_eq!(crop(Some(listed)), Some(listed));
    assert_eq!(
        crop(Some(frame.translate(2000, 0))),
        None,
        "it went elsewhere"
    );
    assert_eq!(crop(None), None, "it is not listed any more");
}

/// A window that paints a new position a moment after its report shows it: the frame that
/// still shows the old picture is never joined, and the picture is the page all the same.
#[test]
fn a_page_that_paints_after_its_report_is_not_joined_early() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    page.paint_lag = Duration::from_millis(180);
    let ran = go(&mut page, &[], 30_000);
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
    let ran = go(&mut page, &[], 30_000);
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
    let ran = go(&mut page, &[], 30_000);
    assert_eq!(ran.outcome.says, Some(TOO_SLOW_NOTHING));
    assert!(ran.outcome.picture.is_none());
}

/// Windows locked or the screen changed in the middle of a run: it ends as Done does, with
/// the part joined so far, and says why.
#[test]
fn a_lock_or_a_changed_screen_ends_the_run_with_the_joined_part_and_says_so() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    let ran = go(&mut page, &[(2500, Control::Halt)], 30_000);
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
    let outcome = guarded(|| go(&mut page, &[], 30_000).outcome);
    assert_eq!(outcome.says, Some(FAILED));
    assert!(outcome.picture.is_none());
}

// ---------------------------------------------------------------------------------------
// The independent review of 9d8e729f (`scroll-review.md`): its proofs, kept as tests.

/// When the first wheel step of a run with a slow exact route is sent, in ms from the start.
fn first_wheel_step_at() -> u64 {
    let now = clock();
    let mut dry = Fake::new(20_000, &now, 2010);
    go(&mut dry, &[(3000, Control::Cancel)], 30_000);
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

/// F10. Another program's window comes over the last rows as they come into view (a
/// notification): the frame it got into is not looked at, the run waits for it to go, and
/// the picture is the page.
#[test]
fn a_window_over_the_last_step_is_waited_out_and_never_in_the_picture() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    page.cover_at_end = Some(Duration::from_millis(600));
    let ran = go(&mut page, &[], 30_000);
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
    let ran = go(&mut page, &[], 30_000);
    assert_eq!(ran.outcome.end, End::Early(Why::Covered));
    assert_eq!(ran.outcome.says, Some(COVERED));
    assert_eq!(ran.events, [COVER_WAITING]);
    let height = picture_of(ran, &page);
    assert!((H..2000).contains(&height), "{height}");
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
        30_000,
    );
    assert_eq!(ran.outcome.end, End::Early(Why::UserScrolled));
    assert!(
        page.plans
            .iter()
            .all(|p| p.0 < Duration::from_millis(690) && matches!(p.1, Plan::Wheel(_))),
        "{:?}",
        page.plans
    );
    assert!(picture_of(ran, &page) >= H);
}

/// A part that can no longer be read (its window closed) says that, not that the page
/// changed, and keeps what was joined.
#[test]
fn a_part_that_can_no_longer_be_read_says_so_and_keeps_the_joined_part() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 3);
    page.gone_from = Some(now.get() + Duration::from_millis(2500));
    let ran = go(&mut page, &[], 30_000);
    assert_eq!(ran.outcome.says, Some(GONE));
    let height = picture_of(ran, &page);
    assert!(height > H && height < 3000, "{height}");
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
                let ran = go(&mut page, &[], 30_000);
                let case = format!("route {route}, a window from {comes} ms for {stays} ms");
                assert_eq!(ran.outcome.end, End::Bottom, "{case}");
                assert_eq!(ran.outcome.says, None, "{case}");
                assert_eq!(picture_of(ran, &page), 3000, "{case}");
            }
        }
    }
}

#[test]
fn a_page_that_ignores_wheel_messages_stops_with_the_first_view() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 2010);
    page.per_notch = 0.0;
    let ran = go(&mut page, &[(60_000, Control::Done)], 30_000);
    assert_eq!(ran.outcome.end, End::Early(Why::CannotScroll));
    assert_eq!(ran.outcome.says, Some(NO_ROUTE));
    let took = now.get().duration_since(page.start);
    assert!(took < Duration::from_secs(5), "said after {took:?}");
    assert_eq!(page.plans.len(), 2);
    assert!(ran.events.is_empty());
    assert_eq!(picture_of(ran, &page), H);
}

/// A clipped box in a page that scrolls: the box says that it scrolls, but the page round it
/// takes the turn and the box moves as a whole. The run says that it can't scroll the box, not
/// that the page changed.
#[test]
fn a_box_that_a_turn_moves_as_a_whole_cannot_be_scrolled() {
    let now = clock();
    let mut page = Fake::new(3000, &now, 2010);
    page.per_notch = 0.0;
    let still = go(&mut page, &[], 30_000);
    assert_eq!(still.outcome.end, End::Early(Why::CannotScroll));
    let turn = page.plans[0].0;
    let now = clock();
    let mut page = Fake::new(3000, &now, 2010);
    page.per_notch = 0.0;
    let up = page.crop().translate(0, -133);
    page.rect_shift = Some((now.get() + turn + Duration::from_millis(60), up));
    let ran = go(&mut page, &[], 30_000);
    assert_eq!(page.plans.len(), 1, "one turn is enough");
    assert_eq!(ran.outcome.end, End::Early(Why::CannotScroll));
    assert_eq!(ran.outcome.says, Some(NO_ROUTE));
}

/// A window that lies over the part from the start and stays: nothing is captured, and the
/// line says why.
#[test]
fn a_window_over_the_part_from_the_start_says_why_nothing_was_captured() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 3);
    page.cover_since = Some(now.get());
    page.cover_at_end = Some(Duration::from_secs(600));
    let ran = go(&mut page, &[], 30_000);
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
    let ran = go(&mut page, &[], 30_000);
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
    let ran = go(&mut page, &[], 200);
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
    let ran = go(&mut page, &[(1500, Control::Done)], 30_000);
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
        let ran = go(&mut page, &[], 30_000);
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

/// Every refusal has its own reason, and only a busy program is asked again: an area that is
/// gone does not come back as the same one.
#[test]
fn a_refusal_says_why_and_only_a_busy_program_is_asked_again() {
    let area = ScrollArea {
        window: 1,
        pid: 2,
        owner: 3,
        rect: Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        },
        percent: 100.0,
        view: 20.0,
        depth: 0,
    };
    let says = |why| {
        let outcome = refused(why, &area, Duration::ZERO);
        assert!(outcome.picture.is_none());
        (outcome.end, outcome.says)
    };
    assert_eq!(says(Refusal::AtEnd), (End::Early(Why::AtEnd), Some(AT_END)));
    for busy in [
        Refusal::Area(NoArea::TimedOut),
        Refusal::Report(ReportError::TimedOut),
    ] {
        assert_eq!(
            says(busy),
            (End::Early(Why::Changed), Some(TOO_SLOW_NOTHING))
        );
        assert!(asked_again(busy));
    }
    for over in [
        Refusal::Area(NoArea::Gone),
        Refusal::Report(ReportError::Gone),
        Refusal::Report(ReportError::NotScrollable),
        Refusal::NoRange,
        Refusal::TooSmall,
    ] {
        assert_eq!(says(over), (End::Early(Why::Changed), Some(NOT_OFFERED)));
        assert!(!asked_again(over));
    }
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
    let ran = go(&mut page, &[(90_000, Control::Done)], 30_000);
    assert_eq!(ran.outcome.end, End::Bottom);
    assert_eq!(ran.outcome.says, None);
    assert_eq!(ran.events, [KEY_WAITING]);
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
        let ran = go(&mut page, &[(90_000, Control::Done)], 30_000);
        assert_eq!(ran.outcome.end, End::Bottom, "step {step}");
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
        let ran = go(&mut page, &[(90_000, Control::Done)], 30_000);
        assert_eq!(ran.outcome.end, End::Bottom, "silent from {from} ms");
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
        let ran = go(&mut page, &[(90_000, Control::Done)], 30_000);
        assert_eq!(ran.outcome.end, End::Bottom, "{late} ms late");
        assert_eq!(picture_of(ran, &page), 2000, "{late} ms late");
    }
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
    let ran = go(&mut page, &[(60_000, Control::Done)], 30_000);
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

/// Finding 4: if the window shrinks, grows, or moves during a run, the run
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
            Rect {
                bottom: base.bottom - 60,
                ..base
            },
        ),
        (
            "move-down-auto",
            Rect {
                top: base.top + 60,
                bottom: base.bottom + 60,
                ..base
            },
        ),
        (
            "grow-auto",
            Rect {
                bottom: base.bottom + 60,
                ..base
            },
        ),
    ];
    for (name, shifted) in cases {
        let now = clock();
        let start = now.get();
        let mut page = Fake::new(3000, &now, 3);
        page.rect_shift = Some((start + Duration::from_millis(1200), shifted));
        let ran = go(&mut page, &[(15_000, Control::Done)], 30_000);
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
    let ran = go(&mut page, &[(60_000, Control::Done)], 30_000);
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

/// Asks for something while the frame `at` is taken, whose report then takes its time.
struct During {
    page: Fake,
    ask: Option<(usize, std::sync::mpsc::Sender<Control>)>,
    frames: usize,
}

impl Page for During {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        self.page.read()
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        self.frames += 1;
        if self.ask.as_ref().is_some_and(|(at, _)| *at == self.frames)
            && let Some((_, tx)) = self.ask.take()
        {
            tx.send(Control::Cancel).unwrap();
        }
        self.page.frame()
    }

    fn crop(&self) -> Rect {
        self.page.crop()
    }

    fn routes(&mut self) -> Routes {
        self.page.routes()
    }

    fn covered(&mut self) -> bool {
        false
    }

    fn scroll(&mut self, report: &ScrollReport, plan: Plan) -> Result<(), MoveError> {
        self.page.scroll(report, plan)
    }
}

/// Esc throws the picture away whichever frame it meets, the one that ends the run too.
#[test]
fn esc_during_the_last_frame_throws_the_picture_away() {
    let run_with = |max_height, at| {
        let now = clock();
        let (tx, rx) = channel();
        let mut page = During {
            page: Fake::new(1200, &now, 2010),
            ask: (at > 0).then_some((at, tx)),
            frames: 0,
        };
        let mut timer = Fixed {
            now: Rc::clone(&now),
            script: Vec::new(),
        };
        let outcome = run(
            &mut page,
            &mut timer,
            &rx,
            Options { max_height },
            &mut |_| {},
        );
        (outcome.end, outcome.picture.is_some(), page.frames)
    };
    for (max_height, end) in [(30_000, End::Bottom), (900, End::Limit)] {
        let (ended, kept, frames) = run_with(max_height, 0);
        assert_eq!((ended, kept), (end, true));
        for at in frames - 1..=frames {
            assert_eq!(
                run_with(max_height, at),
                (End::Cancelled, false, at),
                "{end:?}"
            );
        }
    }
}

/// Done right after a picture loaded, before Facet saw it twice: it is in the picture.
#[test]
fn done_right_after_a_picture_loaded_takes_it() {
    for done in (2455..2800).step_by(15) {
        let now = clock();
        let mut page = Fake::new(900, &now, 2010);
        let at = now.get() + Duration::from_millis(2450);
        page.late_load = vec![(at, 690, 875)];
        let ran = go(&mut page, &[(done, Control::Done)], 30_000);
        let picture = ran.outcome.picture.expect("a picture").bgra;
        assert!(picture == page.rows.concat(), "Done at {done} ms");
        assert!(
            ran.took < Duration::from_millis(done + 1000),
            "{:?}",
            ran.took
        );
    }
}

mod changes;
mod feeds;
mod late;
mod real;
mod vanish;
