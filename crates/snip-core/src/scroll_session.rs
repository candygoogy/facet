//! One scrolling capture, off the UI thread: reads the part's scroll report, takes frames,
//! moves the page as [`ScrollFlow`] says, feeds the stitcher and hands back one tall picture.
//!
//! [`run`] is the loop itself, written against [`Page`] and [`Clock`] so tests drive it with
//! a made-up page and a fake clock. [`start`] runs it on a thread of its own against the
//! real screen ([`LivePage`]). Never a wrong picture: every doubt ends the run early with the
//! rows joined so far, and the reason goes with them.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use snip_capture::scroll_frames::MonitorFrames;
use snip_capture::scroll_move::{
    MessageWheel, MoveError, Mover, PartWindow, Percent, Plan, Routes, Timing, Wheel, choose,
    timed_scroll, times_the_exact_route,
};
use snip_capture::scroll_report::{ReportError, ScrollOwner, ScrollReader, ScrollReport};
use snip_geometry::{Bitmap, Monitor, Point, Rect, Size};
use snip_stitch::{Guide, Part, Step, Stitcher};
use tracing::{error, info, warn};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use places::Places;

use crate::scroll_flow::{Command, End, Input, Phase, Policy, ScrollFlow, Seen, Why};

/// The one-line messages of a scrolling capture.
pub(crate) const NOT_OFFERED: &str = "This part can\u{2019}t be captured by scrolling";
pub(crate) const NEAR_LIMIT: &str = "Almost at the maximum height";
pub(crate) const AT_LIMIT: &str = "Reached the maximum height";
pub(crate) const BEFORE_LIMIT: &str =
    "Stopped before the maximum height: the next part would not fit";
pub(crate) const LOST: &str = "Couldn\u{2019}t line up the next part. Kept the part before it";
pub(crate) const CHANGED: &str = "The page changed while scrolling. Kept the part before it";
pub(crate) const UNSETTLED: &str = "The page kept moving. Kept the part before it";
pub(crate) const UNSETTLED_NOTHING: &str = "The page keeps moving. Nothing was captured";
pub(crate) const HAND_LOST: &str = "Lost the place. Scroll back up a little to carry on";
pub(crate) const ADMIN: &str = "This window runs as administrator. Scroll it yourself";
pub(crate) const NO_ROUTE: &str = "Facet can\u{2019}t scroll this part. Scroll it yourself";
pub(crate) const NOTHING: &str = "Nothing was captured";
pub(crate) const TOO_SLOW: &str = "The app took too long to answer. Kept the part before it";
pub(crate) const TOO_SLOW_NOTHING: &str = "The app took too long to answer";
pub(crate) const HALTED: &str =
    "Scrolling stopped: the screen was locked, turned off or changed. Kept the part before it";
pub(crate) const FAILED: &str = "Something went wrong while scrolling. Nothing was kept";
pub(crate) const QUIT_HELD: &str = "Kept the scrolling capture. Quit again to close Facet";
pub(crate) const COVER_WAITING: &str = "Another window is in the way. Waiting for it to go";
pub(crate) const KEY_WAITING: &str = "Ctrl or Shift is held down. Waiting for you to let go";
pub(crate) const COVERED: &str = "Another window stayed in the way. Kept the part before it";
pub(crate) const COVERED_NOTHING: &str = "Another window stayed in the way. Nothing was captured";
pub(crate) const GONE: &str = "Couldn\u{2019}t read the part any more. Kept the part before it";
pub(crate) const HELD_BACK: &str = "The last part was hidden or still loading and was left out";
pub(crate) const SHORT_OF_MEMORY: &str =
    "Not enough memory for the whole picture. Kept the first part";

/// The smallest part worth scrolling, a side in physical pixels.
const MIN_SIDE: u32 = 64;
/// From this share of the maximum height on, the user is told once.
const NEAR_LIMIT_SHARE: f64 = 0.9;
/// Reads tried in a row before the app counts as too slow.
const READ_TRIES: u8 = 2;
/// How long an app may go on answering no report in time before the run ends: a busy one
/// needs a moment, and nothing is joined meanwhile.
const ANSWER_WAIT: Duration = Duration::from_secs(3);
/// How long the part under the pick is looked for before the run is refused, and how often.
const PART_WAIT: Duration = Duration::from_secs(2);
const PART_GAP: Duration = Duration::from_millis(100);
/// How wide a scroll bar is at 100% (`SM_CXVSCROLL`), left out of the frames.
const SCROLL_BAR_DIP: f32 = 17.0;
/// How long another program's window may lie over the part before the run ends: a
/// notification shows for five seconds unless the user set it longer. After `COVER_SAY`
/// the user is told what the run waits for; it looks again every `COVER_GAP`.
const COVER_WAIT: Duration = Duration::from_secs(7);
const COVER_SAY: Duration = Duration::from_secs(1);
const COVER_GAP: Duration = Duration::from_millis(50);
/// For how long after a scroll began the report is read between two captures, and how often,
/// while a picture may have floated ([`places`]).
const LOOK_FOR: Duration = Duration::from_millis(400);
const LOOK_GAP: Duration = Duration::from_millis(10);

/// What the session needs from the screen.
pub(crate) trait Page {
    /// One report of the scrolled part.
    fn read(&mut self) -> Result<ScrollReport, ReportError>;
    /// The crop as it is on screen now: packed four-byte pixels. `None` when no picture
    /// could be taken.
    fn frame(&mut self) -> Option<Vec<u8>>;
    /// The rectangle the frames show, physical screen pixels.
    fn crop(&self) -> Rect;
    /// Which ways of moving the part can be used now.
    fn routes(&mut self) -> Routes;
    /// Carries out one move, planned from `report`.
    fn scroll(&mut self, report: &ScrollReport, plan: Plan) -> Result<(), MoveError>;
    /// Another program's window lies over the part: it would be in a frame taken now.
    fn covered(&mut self) -> bool;
}

/// Time, and waiting for the bar.
pub(crate) trait Clock {
    /// Now.
    fn now(&self) -> Instant;
    /// Waits up to `d` for something from the bar.
    fn wait(&mut self, d: Duration, controls: &Receiver<Control>) -> Option<Control>;
}

/// What the bar and the input watch tell a running session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    /// The bar's Auto button.
    ToggleAuto,
    /// Done or Enter: keep what there is.
    Done,
    /// Esc or the cross: throw it away.
    Cancel,
    /// Windows locked, went to sleep, turned the display off or changed the monitors: keep
    /// what there is, as Done does, and say so.
    Halt,
    /// The user's own wheel, keys or scroll bar.
    UserScrolled,
}

/// Who moves the page, for the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Facet scrolls.
    Auto,
    /// The user scrolls.
    Hand,
    /// By hand, waiting for the user to scroll back to the last joined part.
    Waiting,
}

/// What a running session tells the UI thread.
#[derive(Debug)]
pub(crate) enum ScrollEvent {
    /// The run has its part: the bar and border go round `crop`.
    Started {
        /// The rectangle being captured, physical screen pixels.
        crop: Rect,
    },
    /// Rows joined so far, and who scrolls.
    Progress {
        /// The picture's height so far, physical pixels.
        height: u32,
        /// Who moves the page.
        mode: Mode,
        /// Where on the page the picture begins, physical pixels from its top.
        from: u32,
        /// The top of what the part shows now, on the page.
        top: u32,
        /// The whole page's height.
        total: u32,
    },
    /// A one-line message while the run goes on.
    Say(&'static str),
    /// Over.
    Ended(Outcome),
}

/// How a run ended and what it kept.
#[derive(Debug)]
pub(crate) struct Outcome {
    /// Why it ended.
    pub end: End,
    /// The tall picture; `None` when thrown away or nothing was captured.
    pub picture: Option<Bitmap>,
    /// The one line to show with it, if any.
    pub says: Option<&'static str>,
}

/// What a run is given.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Options {
    /// Facet scrolls from the start.
    pub auto: bool,
    /// The tallest picture, physical pixels (`[screenshots] scroll_max_height`).
    pub max_height: u32,
}

/// The line that goes with an end.
fn says(end: End) -> Option<&'static str> {
    match end {
        End::Bottom | End::Done | End::Cancelled => None,
        End::Limit => Some(AT_LIMIT),
        End::Early(Why::Lost) => Some(LOST),
        End::Early(Why::Changed) => Some(CHANGED),
        End::Early(Why::Unsettled) => Some(UNSETTLED),
        End::Early(Why::Covered) => Some(COVERED),
    }
}

/// One capture between two reports.
struct Sample {
    report: ScrollReport,
    frame: Vec<u8>,
    position: f64,
    extent: f64,
}

/// The last capture the stitcher took.
struct Joined {
    position: f64,
    /// Its offset from the first frame, as the stitcher gave it.
    offset: usize,
    frame: Vec<u8>,
    guide: Guide,
}

/// Why no capture could be taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fail {
    /// The app did not answer a report in time, twice.
    Slow,
    /// The part is gone, stopped scrolling or gave no picture.
    Gone,
}

/// The rows as one picture, and whether rows had to be left off its end because there was
/// not enough memory for all of them in one piece. Each row is freed as soon as it is
/// copied.
fn picture(rows: Vec<Box<[u8]>>, width: u32) -> (Option<Bitmap>, bool) {
    picture_with(rows, width, |bgra, bytes| {
        bgra.try_reserve_exact(bytes).is_ok()
    })
}

/// [`picture`] with the memory asked for through `reserve` (bytes wanted; whether they
/// were had). When the whole picture cannot be had, a quarter of the rows goes from the
/// end, which gives their memory back too, until the rest fits: what was joined first is
/// kept instead of nothing.
fn picture_with(
    mut rows: Vec<Box<[u8]>>,
    width: u32,
    reserve: impl Fn(&mut Vec<u8>, usize) -> bool,
) -> (Option<Bitmap>, bool) {
    let stride = width as usize * 4;
    let whole = rows.len();
    let mut bgra = Vec::new();
    while !rows.is_empty() && !reserve(&mut bgra, rows.len() * stride) {
        rows.truncate(rows.len() * 3 / 4);
    }
    let short = rows.len() < whole;
    let Some(height) = u32::try_from(rows.len()).ok().filter(|h| *h > 0) else {
        return (None, short);
    };
    for row in rows {
        bgra.extend_from_slice(&row);
    }
    (
        Some(Bitmap {
            size: Size {
                w: width,
                h: height,
            },
            bgra,
        }),
        short,
    )
}

/// The run's own time: the clock's, less the time another window lay over the part. That
/// time is no time of the page's, so it counts against none of its waits: not the settle
/// time, not a move's, not a blank picture's.
fn run_time(clock: &dyn Clock, hidden: Duration) -> Instant {
    let now = clock.now();
    now.checked_sub(hidden).unwrap_or(now)
}

/// The line for a move Facet cannot make: the user scrolls from there.
fn cannot_move(why: MoveError) -> &'static str {
    if why == MoveError::Denied {
        ADMIN
    } else {
        NO_ROUTE
    }
}

/// One move of the page towards `target`, from where `sample` saw it. `measure`: Facet
/// scrolls, so where the page stands now is where its last step settled (moves back in a
/// row have no push between them to tell the mover).
fn move_page(
    page: &mut dyn Page,
    mover: &mut Option<Mover>,
    sample: Option<&Sample>,
    target: f64,
    height: u32,
    measure: bool,
) -> Result<(), MoveError> {
    let sample = sample.ok_or(MoveError::NoRoute)?;
    if mover.is_none() {
        let routes = page.routes();
        match choose(routes) {
            Some(route) => {
                info!(?route, "scroll: route chosen");
                *mover = Some(Mover::new(route));
            }
            // The exact route is still being timed and nothing else moves this part: no
            // move yet. The flow asks again.
            None if routes.percent == Percent::Trying => return Ok(()),
            None => return Err(MoveError::NoRoute),
        }
    }
    let m = mover.as_mut().ok_or(MoveError::NoRoute)?;
    if measure {
        m.landed(sample.position, sample.extent - sample.position < 0.5);
    }
    let plan = m.plan(sample.position, target, f64::from(height))?;
    let sent = page.scroll(&sample.report, plan);
    #[cfg(test)]
    trace::moved(&format!(
        "from {} to {target}: {plan:?} {sent:?}",
        sample.position
    ));
    sent
}

/// Runs one scrolling capture to its end. `emit` gets the progress; the outcome is
/// returned (and not emitted).
pub(crate) fn run(
    page: &mut dyn Page,
    clock: &mut dyn Clock,
    controls: &Receiver<Control>,
    options: Options,
    emit: &mut dyn FnMut(ScrollEvent),
) -> Outcome {
    let crop = page.crop();
    let (width, height) = (crop.width(), crop.height());
    let none = |end, says| Outcome {
        end,
        picture: None,
        says,
    };
    // The maximum is the picture's: a part taller than it still gives its first screen,
    // and the run says that the maximum is reached.
    let limit = options.max_height.max(height);
    let Some(mut stitcher) = Stitcher::new(width as usize, height as usize, limit as usize) else {
        return none(End::Early(Why::Changed), Some(NOT_OFFERED));
    };
    // How long another window has lain over the part so far ([`run_time`]).
    let mut hidden = Duration::ZERO;
    // A move that could not be sent because another window lay over every place of the
    // picked window to aim at, or because the user holds a key that changes what a wheel
    // turn does: sent as soon as that is over.
    let mut held: Option<f64> = None;
    // Since when such a key has held the move back, and whether that was said.
    let mut key_since: Option<Instant> = None;
    let mut told_key = false;
    let mut flow = ScrollFlow::new(Policy::new(height), options.auto, clock.now());
    let mut mover: Option<Mover> = None;
    let mut last: Option<Sample> = None;
    // The first settled frame: the picture of a page that never moved.
    let mut first: Option<Vec<u8>> = None;
    let mut taken: Option<Joined> = None;
    let mut slow = false;
    // Since when no report has been answered in time.
    let mut silent_since: Option<Instant> = None;
    let mut gone = false;
    let mut halted = false;
    // Since when another program's window lies over the part, and whether that was said.
    let mut covered_since: Option<Instant> = None;
    let mut told_cover = false;
    // Since when a picture that shows whole has been blank.
    let mut blank_since: Option<Instant> = None;
    let mut joined = 0u32;
    let mut told_near = false;
    let mut told_lost = false;
    let mut shown = (0u32, Mode::Auto, 0u32, 0u32);
    // Where on the page the first frame was taken.
    let mut origin: Option<f64> = None;
    // Which pictures are the page's own ([`places`]).
    let mut places = Places::default();
    // When the last scroll began, the user's or Facet's.
    let mut scrolled: Option<Instant> = None;
    let mut input = Input::Tick;
    let end = loop {
        if input == Input::UserScrolled {
            scrolled = Some(clock.now());
        }
        let mut command = flow.on(run_time(clock, hidden), input);
        // The bar comes first, except before a push: the flow waits for that answer.
        if !matches!(command, Command::Push | Command::End(_))
            && let Ok(control) = controls.try_recv()
        {
            halted |= control == Control::Halt;
            if control == Control::UserScrolled {
                scrolled = Some(clock.now());
            }
            command = flow.on(run_time(clock, hidden), control_input(control));
        }
        // Facet could not go on moving a page that is still there: the user scrolls it.
        if flow.take_handed_over() {
            info!("scroll: no move of Facet's moves the page; by hand from here");
            emit(ScrollEvent::Say(NO_ROUTE));
        }
        // A notch is measured only from a step that began and ended with Facet scrolling:
        // once the user has the page, the step still under way says nothing, and a move
        // still held back is not made.
        if flow.phase() != Phase::Auto {
            held = None;
            key_since = None;
            if let Some(m) = mover.as_mut() {
                m.forget();
            }
        }
        let mode = match flow.phase() {
            Phase::Auto => Mode::Auto,
            Phase::Hand => Mode::Hand,
            Phase::Lost => Mode::Waiting,
            Phase::Ended(_) => shown.1,
        };
        // Where the view is on the page, for the preview rail: told again when it has
        // moved by a four-hundredth of the page.
        let (top, total) = last.as_ref().map_or((0, 0), |l| {
            (
                l.position.round() as u32,
                (l.extent.round() as u32).saturating_add(height),
            )
        });
        let notch = top / (total / 400).max(1);
        if (joined, mode, notch, total) != shown {
            shown = (joined, mode, notch, total);
            emit(ScrollEvent::Progress {
                height: joined,
                mode,
                from: origin.map_or(top, |o| o.round() as u32),
                top,
                total,
            });
        }
        if mode == Mode::Waiting {
            if !told_lost {
                told_lost = true;
                emit(ScrollEvent::Say(HAND_LOST));
            }
        } else {
            told_lost = false;
        }
        input = match command {
            Command::End(end) => break end,
            Command::Wait(d) => match look_on(page, clock, controls, &mut places, d, scrolled) {
                Some(control) => {
                    halted |= control == Control::Halt;
                    control_input(control)
                }
                None => Input::Tick,
            },
            Command::Capture => {
                // A move that was held back goes first, when a place to aim at is free.
                let mut blocked = false;
                let mut refused = None;
                let mut key = false;
                if let Some(target) = held.take() {
                    match move_page(page, &mut mover, last.as_ref(), target, height, true) {
                        Ok(()) => {}
                        Err(why @ (MoveError::Covered | MoveError::KeyHeld)) => {
                            held = Some(target);
                            blocked = true;
                            key = why == MoveError::KeyHeld;
                        }
                        Err(why) => refused = Some(why),
                    }
                }
                if !key {
                    key_since = None;
                    told_key = false;
                }
                if let Some(why) = refused {
                    // Facet can't move this part: the user can, and the run goes on.
                    info!(?why, "scroll: no automatic move; by hand from here");
                    emit(ScrollEvent::Say(cannot_move(why)));
                    Input::UserScrolled
                } else if key && !page.covered() {
                    // The user holds Ctrl or Shift for something else. The run waits until
                    // the key is up, however long that is, and says so after a moment.
                    let now = clock.now();
                    let since = *key_since.get_or_insert(now);
                    if now.duration_since(since) >= COVER_SAY && !told_key {
                        told_key = true;
                        emit(ScrollEvent::Say(KEY_WAITING));
                    }
                    covered_since = None;
                    let heard = clock.wait(COVER_GAP, controls);
                    hidden += clock.now().duration_since(now);
                    match heard {
                        Some(control) => {
                            halted |= control == Control::Halt;
                            control_input(control)
                        }
                        None => Input::Tick,
                    }
                } else if blocked || page.covered() {
                    // No frame is looked at while another window lies over the part (a
                    // notification, a pop-up, another window of the same program): it would
                    // be in the picture. The run waits for it to go, says so after a
                    // moment, and ends with what it has when it stays.
                    let now = clock.now();
                    let waited = now.duration_since(*covered_since.get_or_insert(now));
                    // While Facet scrolls, a cover that stays ends the run. By hand the run
                    // waits as long as the user does: the pointer is theirs, and a link's
                    // address bubble goes when they move it.
                    if waited >= COVER_WAIT && flow.phase() == Phase::Auto {
                        break End::Early(Why::Covered);
                    }
                    if waited >= COVER_SAY && !told_cover {
                        told_cover = true;
                        emit(ScrollEvent::Say(COVER_WAITING));
                    }
                    let heard = clock.wait(COVER_GAP, controls);
                    hidden += clock.now().duration_since(now);
                    match heard {
                        Some(control) => {
                            halted |= control == Control::Halt;
                            control_input(control)
                        }
                        None => Input::Tick,
                    }
                } else {
                    let began = clock.now();
                    let (sample, stable) = match capture(page, &mut places) {
                        Ok(captured) => captured,
                        // The app is busy: asked again for a while. That time is none of
                        // the page's, which may have stood still just as well.
                        Err(Fail::Slow)
                            if clock
                                .now()
                                .duration_since(*silent_since.get_or_insert(began))
                                < ANSWER_WAIT =>
                        {
                            let heard = clock.wait(COVER_GAP, controls);
                            hidden += clock.now().duration_since(began);
                            input = match heard {
                                Some(control) => {
                                    halted |= control == Control::Halt;
                                    control_input(control)
                                }
                                None => Input::Tick,
                            };
                            continue;
                        }
                        Err(fail) => {
                            slow = fail == Fail::Slow;
                            gone = fail == Fail::Gone;
                            break End::Early(Why::Changed);
                        }
                    };
                    silent_since = None;
                    // The report has caught up with a window that was ahead of it: this is
                    // the place where the last frame was joined, and that frame is right.
                    if let (Some(t), Some(origin)) = (taken.as_mut(), origin)
                        && (origin + t.offset as f64 - sample.position).abs() < 0.5
                        && (t.position - sample.position).abs() >= 0.5
                        && stitcher.same_content(&t.frame, &sample.frame, &t.guide)
                    {
                        t.position = sample.position;
                    }
                    if page.covered() {
                        // It came while the frame was taken: that frame is not looked at.
                        Input::Tick
                    } else {
                        covered_since = None;
                        told_cover = false;
                        // The stitcher's own test: the same picture outside what may move.
                        let mut still = last.as_ref().is_some_and(|l| {
                            sample.report.guide(crop).is_some_and(|guide| {
                                stitcher.same_content(&l.frame, &sample.frame, &guide)
                            })
                        });
                        // A provider can report its new position before the window has painted
                        // it: a frame that still shows the last joined picture is not this
                        // position's.
                        if taken.as_ref().is_some_and(|t| {
                            (t.position - sample.position).abs() >= 0.5
                                && stitcher.same_content(&t.frame, &sample.frame, &t.guide)
                        }) {
                            still = false;
                        }
                        // The faster pace is for plain text only: a whole, steady report with no
                        // picture in it and nothing still loading.
                        flow.set_plain_text(
                            stable
                                && !sample.report.truncated
                                && !sample.report.parts.iter().any(|part| part.media)
                                && stitcher.pending_media().is_empty(),
                        );
                        // A step of Facet's own that stands short of where it should end may
                        // have stalled, and its frame need not be from the reported place.
                        let at_end = sample.position < 0.5 || sample.extent - sample.position < 0.5;
                        flow.set_rest(mover.as_ref().map_or(Duration::ZERO, |m| {
                            m.rest(sample.position, at_end, f64::from(height))
                        }));
                        let seen = Seen {
                            position: sample.position,
                            extent: sample.extent,
                            stable,
                            still,
                        };
                        #[cfg(test)]
                        trace::seen(&sample, stable, still);
                        last = Some(sample);
                        Input::Seen(seen)
                    }
                }
            }
            Command::Push => {
                let Some(sample) = last.as_ref() else {
                    break End::Early(Why::Changed);
                };
                if flow.phase() == Phase::Auto
                    && let Some(m) = mover.as_mut()
                {
                    m.landed(sample.position, sample.extent - sample.position < 0.5);
                }
                let mut guide = sample.report.guide(crop);
                if let (Some(t), Some(new)) = (&taken, &mut guide) {
                    rows::keep_identities((&t.guide, &t.frame), (new, &sample.frame), crop.width());
                }
                // A picture that shows whole but blank may still be loading: it gets its
                // time, by hand too, and is then taken as it is.
                let now = run_time(clock, hidden);
                if blank_since.is_some_and(|since| now.duration_since(since) >= flow.pending_max())
                {
                    stitcher.accept_pending();
                    blank_since = None;
                }
                // The stitcher takes a frame at an unchanged position only to fill in
                // pictures that were loading: with none, the frame it already has stands.
                let again = taken.as_ref().filter(|t| {
                    (t.position - sample.position).abs() < 0.5
                        && stitcher.pending_media().is_empty()
                });
                // Above where the picture ends there is nothing to add and nothing is
                // lost, wherever the user looks. Only a picture that was still blank is
                // looked at again there (the stitcher's revisit).
                let behind = taken
                    .as_ref()
                    .filter(|t| sample.position < t.position - 0.5);
                let floated = again.is_none()
                    && behind.is_none()
                    && taken
                        .as_ref()
                        .zip(guide.as_ref())
                        .is_some_and(|(t, view)| places.floated(&t.guide, view));
                if floated {
                    info!("scroll: a picture floated over the last view and is gone");
                }
                let step = match (again, behind, &guide) {
                    _ if floated => Step::Lost,
                    (Some(t), _, _) => Step::Accepted(t.offset),
                    (None, _, None) => Step::Invalid,
                    (None, Some(t), Some(guide)) => {
                        let looked = if stitcher.pending_media().is_empty() {
                            Step::Lost
                        } else {
                            stitcher.push(&sample.frame, Some(guide.clone()))
                        };
                        if looked == Step::Invalid {
                            Step::Invalid
                        } else {
                            Step::Accepted(t.offset)
                        }
                    }
                    (None, None, Some(guide)) => stitcher.push(&sample.frame, Some(guide.clone())),
                };
                let new = again.is_none() && behind.is_none();
                #[cfg(test)]
                trace::pushed(guide.as_ref(), step, new);
                // What the stitcher waits for now, this frame included. Only a picture
                // that shows whole is worth waiting for in place; one that is cut off by
                // the view's end needs the next frames, not time.
                let blank = whole_and_blank(&stitcher, guide.as_ref(), height);
                if blank {
                    blank_since.get_or_insert(now);
                } else {
                    blank_since = None;
                }
                match step {
                    Step::Accepted(offset) => {
                        let reach = u32::try_from(offset)
                            .unwrap_or(u32::MAX)
                            .saturating_add(height);
                        joined = joined.max(reach);
                        if first.is_none() {
                            first = Some(sample.frame.clone());
                            origin = Some(sample.position);
                        }
                        if new && let Some(guide) = guide {
                            places.joined(&guide, height, taken.is_none());
                            taken = Some(Joined {
                                position: sample.position,
                                offset,
                                frame: sample.frame.clone(),
                                guide,
                            });
                        }
                    }
                    // The bar keeps the height that is joined: with a picture that stays at
                    // the view's end the picture ends up to a view short of the limit.
                    Step::Limit | Step::Lost | Step::Invalid => {}
                }
                if !told_near
                    && f64::from(joined) >= f64::from(limit) * NEAR_LIMIT_SHARE
                    && step != Step::Limit
                {
                    told_near = true;
                    emit(ScrollEvent::Say(NEAR_LIMIT));
                }
                // The flow waits in place only for what waiting can help.
                Input::Pushed {
                    step,
                    pending: blank,
                }
            }
            Command::ScrollTo(target) => {
                scrolled = Some(clock.now());
                // The flow moves on with pictures still blank only when their time is
                // over: what showed whole is taken as it is before it leaves the view.
                if !stitcher.pending_media().is_empty() {
                    stitcher.accept_pending();
                }
                match move_page(
                    page,
                    &mut mover,
                    last.as_ref(),
                    target,
                    height,
                    flow.phase() == Phase::Auto,
                ) {
                    Ok(()) => Input::Tick,
                    // Another window lies over every place of the picked window a wheel
                    // message could go to: nothing is sent to anything else. Held until a
                    // place is free; the capture step waits as for any cover. The same
                    // while a key is down that would turn the step into a zoom.
                    Err(MoveError::Covered | MoveError::KeyHeld) => {
                        held = Some(target);
                        Input::Tick
                    }
                    Err(why) => {
                        // Facet can't move this part: the user can, and the run goes on.
                        info!(?why, "scroll: no automatic move; by hand from here");
                        emit(ScrollEvent::Say(cannot_move(why)));
                        Input::UserScrolled
                    }
                }
            }
        };
    };
    if !end.keeps() {
        return none(end, None);
    }
    // A picture that showed whole and stayed blank has had its time when the run ends
    // without another push or move (it first showed whole at the page's end): taken as it
    // is, as it would be before a move.
    if blank_since
        .is_some_and(|since| run_time(clock, hidden).duration_since(since) >= flow.pending_max())
    {
        stitcher.accept_pending();
    }
    // The rows' own memory ran out: that ended the run, not the maximum height.
    let no_memory = stitcher.allocation_failed();
    // Rows the stitcher holds back at the end (a picture that was still blank, a row that
    // did not line up, what a fixed bar hid to the last) are not in the picture, though
    // the bar counted them.
    let (rows, cut) = stitcher.finish_with_cut();
    let held_back = cut > 0;
    if slow {
        // Only what was joined and checked is kept; with nothing joined, nothing is.
        let (picture, _) = picture(rows, width);
        return Outcome {
            end,
            says: Some(if picture.is_some() {
                TOO_SLOW
            } else {
                TOO_SLOW_NOTHING
            }),
            picture,
        };
    }
    let (picture, short) = if rows.is_empty() {
        // Nothing was joined: the first settled frame alone is still a true picture.
        (
            first.map(|bgra| Bitmap {
                size: Size {
                    w: width,
                    h: height,
                },
                bgra,
            }),
            false,
        )
    } else {
        picture(rows, width)
    };
    Outcome {
        end,
        says: if picture.is_none() {
            // Why there is nothing, where the end tells: something on the page never stood
            // still from the first frame on, or another window lay over the part all along.
            Some(match end {
                End::Early(Why::Unsettled) => UNSETTLED_NOTHING,
                End::Early(Why::Covered) => COVERED_NOTHING,
                _ => NOTHING,
            })
        } else if short || no_memory {
            Some(SHORT_OF_MEMORY)
        } else if halted {
            Some(HALTED)
        } else if gone {
            Some(GONE)
        } else if end == End::Limit {
            Some(limit_line(picture.as_ref().map_or(0, |p| p.size.h), limit))
        } else {
            says(end).or(held_back.then_some(HELD_BACK))
        },
        picture,
    }
}

/// The line for a run the maximum height ended: that it was reached, when the picture has
/// that many rows; otherwise that the run stopped before it (the stitcher takes whole
/// views where a picture stays at the view's end, so the last one may not have fitted).
fn limit_line(rows: u32, limit: u32) -> &'static str {
    if rows >= limit {
        AT_LIMIT
    } else {
        BEFORE_LIMIT
    }
}

/// Whether the stitcher waits for a picture that shows whole in the frame (`guide`'s parts
/// are relative to it, `height` rows tall) and is still blank.
fn whole_and_blank(stitcher: &Stitcher, guide: Option<&Guide>, height: u32) -> bool {
    guide.is_some_and(|guide| {
        stitcher.pending_media().iter().any(|(id, _)| {
            guide
                .parts
                .iter()
                .any(|part| part.id == *id && part.y.end <= height as i32)
        })
    })
}

/// `run` with a certain end: a panic in it (a bug, or a library's) becomes an outcome that
/// keeps nothing and says so, so the run's owner always hears that it is over.
pub(crate) fn guarded(run: impl FnOnce() -> Outcome) -> Outcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| {
        error!("scroll: the session panicked; nothing is kept");
        Outcome {
            end: End::Early(Why::Changed),
            picture: None,
            says: Some(FAILED),
        }
    })
}

fn control_input(control: Control) -> Input {
    match control {
        Control::ToggleAuto => Input::ToggleAuto,
        Control::Done | Control::Halt => Input::Done,
        Control::Cancel => Input::Cancel,
        Control::UserScrolled => Input::UserScrolled,
    }
}

/// A frame between two reads, and whether the two reads agree. Both reads tell `places`
/// where the page's pictures are.
fn capture(page: &mut dyn Page, places: &mut Places) -> Result<(Sample, bool), Fail> {
    let before = read(page)?;
    let frame = page.frame().ok_or(Fail::Gone)?;
    let after = read(page)?;
    let (Some(position), Some(extent)) = (before.position(), before.extent()) else {
        return Err(Fail::Gone);
    };
    let stable = before.same_as(&after);
    let crop = page.crop();
    note(places, &before, crop);
    note(places, &after, crop);
    Ok((
        Sample {
            report: before,
            frame,
            position,
            extent,
        },
        stable,
    ))
}

/// Tells `places` where the pictures are in one report, relative to `crop`.
fn note(places: &mut Places, report: &ScrollReport, crop: Rect) {
    let Some(at) = report.position() else {
        return;
    };
    let pictures = report.parts.iter().filter(|p| p.media).map(|p| Part {
        id: p.id,
        x: p.rect.left - crop.left..p.rect.right - crop.left,
        y: p.rect.top - crop.top..p.rect.bottom - crop.top,
        media: true,
    });
    places.note(at, &pictures.collect::<Vec<_>>(), !report.truncated);
}

/// Waits up to `d` for the bar. While a picture may have floated, for a moment after a
/// scroll began (`scrolled`), it reads the report meanwhile: a scroll can be over before the
/// next capture, and only a report on the way shows which pictures move with the page.
fn look_on(
    page: &mut dyn Page,
    clock: &mut dyn Clock,
    controls: &Receiver<Control>,
    places: &mut Places,
    d: Duration,
    scrolled: Option<Instant>,
) -> Option<Control> {
    let until = clock.now() + d;
    loop {
        let now = clock.now();
        let left = until.saturating_duration_since(now);
        let looks = places.in_doubt() && scrolled.is_some_and(|s| now < s + LOOK_FOR);
        if left <= LOOK_GAP || !looks {
            return clock.wait(left, controls);
        }
        if let Some(control) = clock.wait(LOOK_GAP, controls) {
            return Some(control);
        }
        if let Ok(report) = page.read() {
            note(places, &report, page.crop());
        }
    }
}

/// One report; a read the app did not answer in time is tried once more.
fn read(page: &mut dyn Page) -> Result<ScrollReport, Fail> {
    let mut fail = Fail::Gone;
    for _ in 0..READ_TRIES {
        match page.read() {
            Ok(report) => return Ok(report),
            Err(ReportError::TimedOut) => fail = Fail::Slow,
            Err(ReportError::Unavailable) => fail = Fail::Gone,
            Err(ReportError::Gone | ReportError::NotScrollable) => return Err(Fail::Gone),
        }
    }
    Err(fail)
}

// ---------------------------------------------------------------------------------------
// The real screen.

/// The real clock.
struct Real;

impl Clock for Real {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wait(&mut self, d: Duration, controls: &Receiver<Control>) -> Option<Control> {
        match controls.recv_timeout(d) {
            Ok(control) => Some(control),
            Err(RecvTimeoutError::Timeout) => None,
            // The bar is gone: nobody can end the run any more.
            Err(RecvTimeoutError::Disconnected) => Some(Control::Cancel),
        }
    }
}

/// Where the frames of the part come from.
pub(crate) trait FrameSource {
    /// The part as it shows now: packed four-byte pixels of the crop. `None` when no
    /// picture could be taken.
    fn frame(&mut self) -> Option<Vec<u8>>;
}

impl FrameSource for MonitorFrames {
    fn frame(&mut self) -> Option<Vec<u8>> {
        match MonitorFrames::frame(self) {
            Ok(bitmap) => Some(bitmap.bgra),
            Err(e) => {
                warn!("scroll: no frame: {e}");
                None
            }
        }
    }
}

/// The picked part on the real screen.
struct LivePage<F> {
    reader: ScrollReader,
    owner: ScrollOwner,
    frames: F,
    crop: Rect,
    /// Where wheel messages can go, best first ([`wheel_points`]), and the one in use.
    wheels: Vec<MessageWheel>,
    wheel_at: usize,
    /// Where the part stood when the last notches were sent, and whether a report since
    /// then has shown it anywhere else.
    wheel_from: Option<f64>,
    wheel_moved: bool,
    /// The window that shows the part, to see what lies over it.
    window: Option<PartWindow>,
    percent: Percent,
    /// The call that times the exact route, while it has not returned.
    timing: Option<Receiver<Timing>>,
}

impl<F: FrameSource> Page for LivePage<F> {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        let report = self.reader.read(
            &self.owner,
            Instant::now() + snip_capture::scroll_report::READ_DEADLINE,
        )?;
        if report.position() != self.wheel_from {
            self.wheel_moved = true;
        }
        Ok(report)
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        self.frames.frame()
    }

    fn crop(&self) -> Rect {
        self.crop
    }

    fn routes(&mut self) -> Routes {
        if let Some(timing) = &self.timing {
            match timing.try_recv() {
                // Heard already, before the run said that it had started.
                Ok(Timing::Found) => {}
                Ok(Timing::Took(took)) => {
                    info!(
                        ms = took.as_millis() as u64,
                        "scroll: the exact route timed"
                    );
                    self.percent = Percent::Took(took);
                    self.timing = None;
                }
                // The call failed, or the part under the point was not the picked one:
                // the exact route is not taken.
                Err(TryRecvError::Disconnected) => {
                    self.percent = Percent::Took(Duration::MAX);
                    self.timing = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        Routes {
            percent: self.percent,
            wheel_message: !self.wheels.is_empty(),
            // Real wheel input stays off until it has been tried on a real screen.
            wheel_input: false,
        }
    }

    fn scroll(&mut self, report: &ScrollReport, plan: Plan) -> Result<(), MoveError> {
        match plan {
            Plan::Percent(target) => {
                let percent = report.percent_for(target).ok_or(MoveError::Gone)?;
                self.reader
                    .scroll_to(&self.owner, percent)
                    .map_err(|_| MoveError::Gone)
            }
            Plan::Wheel(notches) => {
                let places = self.wheels.len();
                // No report since the last notches has shown the part anywhere else: they
                // went to something else under that place (a scrolling box inside the
                // page). The next place first, then.
                if notches != 0 && self.wheel_from.is_some() && !self.wheel_moved && places > 1 {
                    self.wheel_at = (self.wheel_at + 1) % places;
                    info!(
                        place = self.wheel_at,
                        "scroll: the notches moved nothing; another place"
                    );
                }
                // The first place, from that one on, at which the picked window shows.
                for k in 0..places {
                    let at = (self.wheel_at + k) % places;
                    let Some(wheel) = self.wheels.get_mut(at) else {
                        continue;
                    };
                    match wheel.send(notches) {
                        Err(MoveError::Covered) => {}
                        sent => {
                            if sent.is_ok() && notches != 0 {
                                self.wheel_from = report.position();
                                self.wheel_moved = false;
                            }
                            return sent;
                        }
                    }
                }
                Err(if places == 0 {
                    MoveError::NoRoute
                } else {
                    MoveError::Covered
                })
            }
        }
    }

    fn covered(&mut self) -> bool {
        self.window.is_some_and(|w| w.covered(self.crop))
    }
}

/// Where a wheel message for the part is aimed, best first. A wheel turn goes to what
/// scrolls under its place: in the middle of a page that can be a scrolling box of its own
/// (a code box, a chat pane), which would move instead of the page. So first the part's own
/// scroll bar, the strip at its right edge, where nothing else scrolls; then the middle of
/// the pick, for a part that shows no scroll bar there.
pub(crate) fn wheel_points(part: Rect, middle: Point, scale_percent: u32) -> [Point; 2] {
    let bar = snip_geometry::dip_to_px(SCROLL_BAR_DIP, scale_percent);
    [
        Point {
            x: part.right - (bar / 2).max(1),
            y: middle.y.clamp(part.top, (part.bottom - 1).max(part.top)),
        },
        middle,
    ]
}

/// The longest the start waits for the timing thread to find its part, and how often it
/// listens for Esc meanwhile.
const FOUND_WAIT: Duration = Duration::from_secs(1);
const FOUND_GAP: Duration = Duration::from_millis(25);

/// Starts the call that times the exact route for the part `id` of process `pid` under
/// `point` ([`timed_scroll`]). `None` when the run was ended meanwhile.
fn timing_for(
    point: Point,
    id: u64,
    pid: u32,
    controls: &Receiver<Control>,
) -> Option<Receiver<Timing>> {
    let timing = timed_scroll(point, id, pid);
    part_found(&timing, controls).then_some(timing)
}

/// Waits until the timing thread needs the picked point no more, which is when the run may
/// say that it has started and the shield goes up over that point. A thread that gave up or
/// stays silent for [`FOUND_WAIT`] is waited for no longer. `false` when the run was ended
/// meanwhile.
fn part_found(timing: &Receiver<Timing>, controls: &Receiver<Control>) -> bool {
    let began = Instant::now();
    while began.elapsed() < FOUND_WAIT {
        match timing.recv_timeout(FOUND_GAP) {
            Ok(_) | Err(RecvTimeoutError::Disconnected) => return true,
            Err(RecvTimeoutError::Timeout) => {}
        }
        match controls.try_recv() {
            Err(TryRecvError::Empty) | Ok(Control::ToggleAuto | Control::UserScrolled) => {}
            Ok(Control::Cancel | Control::Done | Control::Halt)
            | Err(TryRecvError::Disconnected) => return false,
        }
    }
    info!("scroll: the timing has not found its part in time");
    true
}

/// The rectangle to capture: the scrolled part cut to the picked `zone`, without the
/// part's scroll bar when the zone reaches it.
pub(crate) fn crop_for(part: Rect, zone: Rect, scale_percent: u32) -> Option<Rect> {
    let mut crop = part.intersect(&zone)?;
    let bar = snip_geometry::dip_to_px(SCROLL_BAR_DIP, scale_percent);
    if crop.right > part.right - bar {
        crop.right = part.right - bar;
    }
    (crop.right > crop.left && crop.width() >= MIN_SIDE && crop.height() >= MIN_SIDE)
        .then_some(crop)
}

/// A scrolling capture under way on its own thread.
pub(crate) struct Session {
    controls: Sender<Control>,
}

impl Session {
    /// A session with no run behind it, and what it is told: for tests of its owner.
    #[cfg(test)]
    pub(crate) fn for_test() -> (Session, Receiver<Control>) {
        let (controls, heard) = channel();
        (Session { controls }, heard)
    }

    /// Tells the run what the bar or the input watch saw.
    pub(crate) fn tell(&self, control: Control) {
        let _ = self.controls.send(control);
    }

    /// [`Session::tell`] as something the bar can keep.
    pub(crate) fn teller(&self) -> impl Fn(Control) + 'static {
        let controls = self.controls.clone();
        move |control| {
            let _ = controls.send(control);
        }
    }
}

/// What [`start`] needs: the picked zone, the monitor it lies on and the renderer's device.
pub(crate) struct Pick {
    /// The zone the user picked, physical pixels on the virtual desktop.
    pub zone: Rect,
    /// The monitor that holds it.
    pub monitor: Monitor,
    /// The renderer's device: the frames get a device of their own on its graphics card.
    pub device: ID3D11Device,
}

/// Starts a scrolling capture of the part under the middle of `pick.zone`. Every event,
/// the end included, goes to `sink` from the session's thread. `None` when the thread
/// could not be started.
pub(crate) fn start(
    pick: Pick,
    options: Options,
    sink: impl Fn(ScrollEvent) + Send + 'static,
) -> Option<Session> {
    let (controls, rx) = channel();
    std::thread::Builder::new()
        .name("snip-scroll".into())
        .spawn(move || {
            // SAFETY: COM for this new thread, left again below when it was entered.
            let entered = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            // Whatever happens in there, the end is told: the App stays busy, and Esc and
            // Enter stay taken, until it hears it.
            let outcome = guarded(|| live(pick, options, &rx, &sink));
            sink(ScrollEvent::Ended(outcome));
            if entered {
                // SAFETY: pairs with the successful CoInitializeEx above; `live` dropped
                // every COM object it made on this thread.
                unsafe { CoUninitialize() };
            }
        })
        .ok()?;
    Some(Session { controls })
}

fn live(
    pick: Pick,
    options: Options,
    controls: &Receiver<Control>,
    sink: &dyn Fn(ScrollEvent),
) -> Outcome {
    let Pick {
        zone,
        monitor,
        device,
    } = pick;
    // Only what the monitor shows can be captured: a part that reaches past its edge is
    // taken as far as it shows.
    let Some(zone) = zone.intersect(&monitor.bounds) else {
        return Outcome {
            end: End::Early(Why::Changed),
            picture: None,
            says: Some(NOT_OFFERED),
        };
    };
    live_with(
        zone,
        monitor.scale_percent,
        |crop| MonitorFrames::new(&device, monitor, crop),
        options,
        controls,
        sink,
    )
}

/// [`live`] with the frames from `frames`, which is given the rectangle to capture: the
/// monitor's capture in the product, the window's own picture on a desktop that is not
/// shown.
fn live_with<F: FrameSource>(
    zone: Rect,
    scale_percent: u32,
    frames: impl FnOnce(Rect) -> Option<F>,
    options: Options,
    controls: &Receiver<Control>,
    sink: &dyn Fn(ScrollEvent),
) -> Outcome {
    let refused = Outcome {
        end: End::Early(Why::Changed),
        picture: None,
        says: Some(NOT_OFFERED),
    };
    let point = Point {
        x: zone.left + (zone.width() / 2) as i32,
        y: zone.top + (zone.height() / 2) as i32,
    };
    let Ok(reader) = ScrollReader::new() else {
        return refused;
    };
    // A program nobody has asked through UI Automation before builds what it reports only
    // when first asked (a browser its page): the part may show up a moment later.
    let looking = Instant::now();
    let found = loop {
        let part = reader.owner_at(point).and_then(|owner| {
            let first = reader
                .read(
                    &owner,
                    Instant::now() + snip_capture::scroll_report::READ_DEADLINE,
                )
                .ok()?;
            first.extent().map(|_| (owner, first))
        });
        if part.is_some() || looking.elapsed() >= PART_WAIT {
            break part;
        }
        // Nothing shows yet, but Esc already ends it.
        match controls.recv_timeout(PART_GAP) {
            Err(RecvTimeoutError::Timeout) | Ok(Control::ToggleAuto | Control::UserScrolled) => {}
            Ok(Control::Cancel | Control::Done | Control::Halt)
            | Err(RecvTimeoutError::Disconnected) => {
                return Outcome {
                    end: End::Cancelled,
                    picture: None,
                    says: None,
                };
            }
        }
    };
    let Some((owner, first)) = found else {
        info!("scroll: nothing under the pick reports its scroll position");
        return refused;
    };
    let Some(crop) = crop_for(first.rect, zone, scale_percent) else {
        return refused;
    };
    let Some(frames) = frames(crop) else {
        return refused;
    };
    // Before any window of Facet's own goes over the part. The picked window is the one
    // under the pick's middle; wheel messages only ever go to it.
    let window = PartWindow::at(point, owner.pid);
    let wheels: Vec<MessageWheel> = window
        .map(|window| {
            wheel_points(first.rect, point, scale_percent)
                .into_iter()
                .filter_map(|at| MessageWheel::at(at, owner.pid, window))
                .collect()
        })
        .unwrap_or_default();
    // Wheel messages move the part wherever its window takes them, and the exact route is
    // then neither timed nor used: the call that times it cuts a move under way short and
    // brings the window to the front. Only a part that nothing else moves is timed, from
    // here, so that by the first move the run knows whether the exact route is fast. That
    // call cannot be called back: should the run end or the user take the page within its
    // two seconds, it still arrives (it moves nothing on a page at rest).
    let timing = if times_the_exact_route(wheels.len()) {
        let Some(timing) = timing_for(point, owner.id, owner.pid, controls) else {
            return Outcome {
                end: End::Cancelled,
                picture: None,
                says: None,
            };
        };
        Some(timing)
    } else {
        None
    };
    let mut page = LivePage {
        reader,
        owner,
        frames,
        crop,
        wheels,
        wheel_at: 0,
        wheel_from: None,
        wheel_moved: false,
        window,
        percent: if timing.is_some() {
            Percent::Trying
        } else {
            Percent::NotTimed
        },
        timing,
    };
    info!(
        width = crop.width(),
        height = crop.height(),
        wheel_places = page.wheels.len(),
        "scroll: started"
    );
    sink(ScrollEvent::Started { crop });
    let outcome = run(&mut page, &mut Real, controls, options, &mut |e| sink(e));
    info!(
        end = ?outcome.end,
        rows = outcome.picture.as_ref().map_or(0, |p| p.size.h),
        "scroll: ended"
    );
    outcome
}

mod places;
mod rows;

#[cfg(test)]
mod hidden;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trace;
