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

struct Fake {
    now: Rc<Cell<Instant>>,
    rows: Vec<Vec<u8>>,
    position: f64,
    /// A move under way: when it starts, where from, where to, how long it glides.
    moving: Option<(Instant, f64, f64, Duration)>,
    routes: Routes,
    /// How long the first move's call takes: the page moves when it returns.
    percent_takes: Duration,
    /// When the first move's call returns.
    trial_done: Option<Instant>,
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
}

impl Fake {
    fn new(total: usize, now: &Rc<Cell<Instant>>, percent_ms: u64) -> Fake {
        Fake {
            now: Rc::clone(now),
            rows: rows(total),
            position: 0.0,
            moving: None,
            routes: Routes {
                percent: Percent::Untried,
                wheel_message: true,
                wheel_input: false,
            },
            percent_takes: Duration::from_millis(percent_ms),
            trial_done: None,
            per_notch: 133.0,
            deny: false,
            plans: Vec::new(),
            user: Vec::new(),
            start: now.get(),
            paint_lag: Duration::ZERO,
            changed: None,
            silent_from: None,
            breaks_from: None,
        }
    }

    fn extent(&self) -> f64 {
        (self.rows.len() - H) as f64
    }

    fn pass(&self, ms: u64) {
        self.now.set(self.now.get() + Duration::from_millis(ms));
    }

    fn settle(&mut self) {
        let now = self.now.get();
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
        if self.silent_from.is_some_and(|t| self.now.get() >= t) {
            return Err(ReportError::TimedOut);
        }
        if self.breaks_from.is_some_and(|t| self.now.get() >= t) {
            std::panic::panic_any("the made-up page broke, as the test asked");
        }
        self.settle();
        let total = self.rows.len() as f64;
        Ok(ScrollReport {
            owner: 1,
            rect: self.crop(),
            percent: self.position / self.extent() * 100.0,
            view: H as f64 / total * 100.0,
            parts: Vec::new(),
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
        let top = painted as usize;
        Some(self.rows[top..top + H].concat())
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
        if self.trial_done.is_some_and(|t| self.now.get() >= t) {
            self.routes.percent = Percent::Took(self.percent_takes);
        }
        self.routes
    }

    fn scroll(&mut self, report: &ScrollReport, plan: Plan) -> Result<(), MoveError> {
        if self.deny && matches!(plan, Plan::Wheel(_)) {
            return Err(MoveError::Denied);
        }
        let now = self.now.get();
        self.plans.push((now.duration_since(self.start), plan));
        let from = report.position().unwrap_or(self.position);
        self.moving = Some(match plan {
            // Exact, once UI Automation lets the call through.
            Plan::Trial(target) => {
                self.routes.percent = Percent::Trying;
                self.trial_done = Some(now + self.percent_takes);
                (
                    now + self.percent_takes,
                    from,
                    target.clamp(0.0, self.extent()),
                    Duration::ZERO,
                )
            }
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
    // The first move tries the exact route; it came back at once, so it stays.
    assert!(matches!(page.plans[0].1, Plan::Trial(_)));
    assert!(
        page.plans[1..]
            .iter()
            .all(|p| matches!(p.1, Plan::Percent(_)))
    );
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
    // The first move tried the exact route and landed two seconds later; from then on
    // one notch, then whole notches.
    assert!(matches!(page.plans[0].1, Plan::Trial(_)));
    assert!(page.plans[1].0 >= Duration::from_millis(2010));
    assert_eq!(page.plans[1].1, Plan::Wheel(1));
    assert!(
        page.plans[1..]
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
/// route is slow: the first move lands, the wheel is refused, the run says so and goes on
/// by hand, and Done keeps what was joined.
#[test]
fn a_part_facet_may_not_move_goes_on_by_hand() {
    let now = clock();
    let mut page = Fake::new(2000, &now, 2010);
    page.deny = true;
    let ran = go(&mut page, &[(6000, Control::Done)], true, 30_000);
    assert_eq!(ran.events, [ADMIN]);
    assert_eq!(ran.modes, [Mode::Auto, Mode::Hand]);
    assert_eq!(ran.outcome.end, End::Done);
    assert_eq!(page.plans.len(), 1, "only the first move reached the page");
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
