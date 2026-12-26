//! One scrolling capture, off the UI thread: reads the part's scroll report, takes frames,
//! moves the page as [`ScrollFlow`] says, feeds the stitcher and hands back one tall picture.
//!
//! [`run`] is the loop itself, written against [`Page`] and [`Clock`] so tests drive it with
//! a made-up page and a fake clock. [`start`] runs it on a thread of its own against the
//! real screen ([`LivePage`]). The run stops early only when it cannot know which place of
//! the page it sees; the rows joined so far stay, and the reason goes with them.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use snip_capture::scroll_frames::MonitorFrames;
use snip_capture::scroll_move::{
    MessageWheel, MoveError, Mover, PartWindow, Percent, Plan, Routes, Timing, Wheel, choose,
    timed_scroll, times_the_exact_route,
};
use snip_capture::scroll_report::{ReportError, ScrollOwner, ScrollReader, ScrollReport};
use snip_geometry::{Bitmap, Monitor, Point, Rect, Size};
use snip_stitch::{Guide, Step, Stitcher, Stood};
use tracing::{error, info, warn};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::scroll_flow::{Command, End, Input, Phase, Policy, ScrollFlow, Seen, Why};

/// The one-line messages of a scrolling capture.
pub(crate) const NOT_OFFERED: &str = "This part can\u{2019}t be captured by scrolling";
pub(crate) const NEAR_LIMIT: &str = "Almost at the maximum height";
pub(crate) const AT_LIMIT: &str = "Reached the maximum height";
pub(crate) const BEFORE_LIMIT: &str =
    "Stopped before the maximum height: the next part would not fit";
pub(crate) const LOST: &str = "Couldn\u{2019}t line up the next part. Kept the part before it";
pub(crate) const CHANGED: &str = "The page changed while scrolling. Kept the part before it";
pub(crate) const HAND_LOST: &str =
    "Lost the place. Pause a moment or scroll back up a little to carry on";
pub(crate) const HELD_BACK: &str = "The last part was hidden or still loading and was left out";
const MISSED_START: &str = "The page moved before the first part was captured";
const UNCONFIRMED: &str = "Couldn\u{2019}t check the last part. It may be missing";
const DOUBTFUL: &str = "The page changed while scrolling. Some parts may look wrong";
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
pub(crate) const SHORT_OF_MEMORY: &str =
    "Not enough memory for the whole picture. Kept the first part";

/// The smallest part worth scrolling, a side in physical pixels.
const MIN_SIDE: u32 = 64;
/// From this share of the maximum height on, the user is told once.
const NEAR_LIMIT_SHARE: f64 = 0.9;
/// Reads tried in a row before the app counts as too slow.
const READ_TRIES: u8 = 2;
/// How long a window may be behind the page's report, and how often it must have been seen
/// in that time, before a frame that does not fit the report is believed.
const SHOWN_AFTER: Duration = Duration::from_secs(2);
/// A picture that changes meanwhile begins that time anew, until this much has gone by.
const SHOWN_LATEST: Duration = Duration::from_secs(6);
const SHOWN_BY_HAND: Duration = Duration::from_millis(500);
const SHOWN_LOOKS: u8 = 5;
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

/// What the session needs from the screen.
pub(crate) trait Page {
    /// Where the page was when picked, before the bar appeared.
    fn picked_position(&self) -> Option<f64> {
        None
    }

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
fn says(end: End, missing: Option<&'static str>, doubtful: bool) -> Option<&'static str> {
    match end {
        End::Bottom | End::Done => missing.or(doubtful.then_some(DOUBTFUL)),
        End::Cancelled => None,
        End::Limit => Some(AT_LIMIT),
        End::Early(Why::Lost) => Some(LOST),
        End::Early(Why::Changed) => Some(CHANGED),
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
    extent: f64,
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
    /// The part moved or changed size while a frame was being taken.
    Changed,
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

/// Offers `sample` to [`Stitcher::renew`] when the page still stands at the last joined
/// view (pictures loaded in place) or scroll-anchored the exact same pixels after content
/// loaded above the view. Updates `taken`, `origin`, and `flow` on success.
fn try_renew(
    stitcher: &mut Stitcher,
    flow: &mut ScrollFlow,
    taken: &mut Option<Joined>,
    origin: &mut Option<f64>,
    sample: &Sample,
    guide: Option<&Guide>,
) -> bool {
    let (Some(t), Some(g)) = (taken.as_mut(), guide) else {
        return false;
    };
    if !stitcher.pending_media().is_empty() || stitcher.in_doubt() {
        return false;
    }
    let same_place = (t.position - sample.position).abs() < 0.5
        && (t.extent - sample.extent).abs() <= 2.0
        && t.frame != sample.frame;
    let anchored = (sample.extent - t.extent).abs() > 2.0
        && ((sample.position - t.position) - (sample.extent - t.extent)).abs() <= 2.5;
    if !same_place && !anchored {
        return false;
    }
    if !stitcher.renew(&sample.frame, g) {
        return false;
    }
    let old_pos = t.position;
    t.frame = sample.frame.clone();
    t.guide = g.clone();
    t.extent = sample.extent;
    if (old_pos - sample.position).abs() >= 0.5 {
        flow.anchored(old_pos, sample.position);
        if let Some(o) = origin.as_mut() {
            *o += sample.position - old_pos;
        }
        t.position = sample.position;
    }
    true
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
    // Where the page has stood, since when, and how often it was seen there.
    let mut stood: Option<(f64, Instant, u8)> = None;
    // Since when the report names that place, and whether the picture stood still there too.
    let mut named = (clock.now(), false);
    // Since when a picture that shows whole has been blank.
    let mut blank_since: Option<Instant> = None;
    let mut joined = 0u32;
    let mut went_back = false;
    let mut told_near = false;
    let mut told_lost = false;
    let mut shown = (0u32, Mode::Auto, 0u32, 0u32);
    // Where on the page the first frame was taken.
    let mut origin: Option<f64> = None;
    let mut start = page.picked_position();
    let mut missed_start = false;
    // Where the scrolled part stood when the run began: moving or resizing it ends the run.
    let mut stands_at: Option<Rect> = None;
    // Consecutive stable, non-moving captures at the same position and extent with matching
    // frames: used to renew the stitcher's reference after late pictures finish loading.
    let mut still_here: u8 = 0;
    // Consecutive stable, non-moving captures at the same position and extent (even while an
    // in-view canvas animates): prevents scroll anchoring from firing on a single stale frame.
    let mut same_spot_here: u8 = 0;
    // Whether Facet was scrolling when the user pressed Done or the run ended.
    let mut was_auto = options.auto;
    let mut input = Input::Tick;
    // Since when a run that shall end looks once more at rows that only look right or at a
    // just-stopped hand view that has not been pushed yet.
    let mut leaving: Option<Instant> = None;
    // A turn can reach the bar before the page reports any movement. A fresh
    // report at the old place does not yet account for that turn.
    let mut turn_from: Option<f64> = None;
    let mut need_final_view = false;
    let end = loop {
        let now = run_time(clock, hidden);
        if leaving.is_none() && !matches!(flow.phase(), Phase::Ended(_)) {
            was_auto = flow.phase() == Phase::Auto;
        }
        let unjoined_hand = flow.phase() == Phase::Hand
            && covered_since.is_none()
            && last.as_ref().zip(taken.as_ref()).is_some_and(|(l, t)| {
                l.position - t.position >= 0.5 && l.position - t.position < f64::from(height)
            });
        let awaiting_turn = turn_from.is_some();
        let mut leave = |input: Input, halted: bool, phase: Phase| {
            let hand = matches!(phase, Phase::Hand | Phase::Lost);
            if input == Input::Done && !halted && (stitcher.in_doubt() || hand) && leaving.is_none()
            {
                // Done can arrive just before the next sample. Go through the
                // usual cover, rectangle and frame checks once more, even if
                // the previous view was already joined.
                leaving = Some(clock.now());
                was_auto = !hand;
                need_final_view = hand;
                if covered_since.is_some() {
                    return Input::Done;
                }
                return Input::UserScrolled;
            }
            // Whatever ends that look, Done was said: the picture is kept. (The bar may be gone
            // by then, which reads as Cancel.)
            if let Some(since) = leaving {
                if halted
                    || input == Input::Cancel
                    || clock.now().duration_since(since) >= SHOWN_AFTER * 5 / 4
                    || (!need_final_view
                        && !awaiting_turn
                        && !stitcher.in_doubt()
                        && !unjoined_hand)
                {
                    return Input::Done;
                }
                // Neither a second Done nor Auto can start a move while finishing.
                if matches!(input, Input::Done | Input::ToggleAuto) {
                    return Input::Tick;
                }
            }
            input
        };
        let position = last.as_ref().map(|l| l.position).or(start);
        let mut control_input = |control| match control {
            Control::UserScrolled => {
                turn_from = position;
                Input::UserScrolled
            }
            Control::ToggleAuto => {
                turn_from = None;
                Input::ToggleAuto
            }
            Control::Done | Control::Halt => Input::Done,
            Control::Cancel => Input::Cancel,
        };
        let mut command = flow.on(now, leave(input, halted, flow.phase()));
        // The bar comes first, except before a push: the flow waits for that answer.
        if !matches!(command, Command::Push | Command::End(_))
            && let Ok(control) = controls.try_recv()
        {
            halted |= control == Control::Halt;
            command = flow.on(now, leave(control_input(control), halted, flow.phase()));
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
            Command::Wait(d) => match clock.wait(d, controls) {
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
                    if leaving.is_some() {
                        need_final_view = true;
                        break End::Done;
                    }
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
                    let (sample, stable, moving) = match capture(page, &mut start) {
                        Ok(captured) => captured,
                        Err(Fail::Slow) if leaving.is_some() => {
                            need_final_view = true;
                            break End::Done;
                        }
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
                    if *stands_at.get_or_insert(sample.report.rect) != sample.report.rect
                        || crop.intersect(&sample.report.rect) != Some(crop)
                    {
                        break End::Early(Why::Changed);
                    }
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
                        if leaving.is_some() {
                            need_final_view = true;
                            break End::Done;
                        }
                        still_here = 0;
                        same_spot_here = 0;
                        Input::Tick
                    } else {
                        if !moving
                            && turn_from.is_some_and(|from| {
                                (sample.position - from).abs() >= 0.5 || sample.report.at_end()
                            })
                        {
                            turn_from = None;
                        }
                        if leaving.is_some() {
                            need_final_view = moving;
                        }
                        covered_since = None;
                        told_cover = false;
                        let guide = sample.report.guide(crop);
                        // The stitcher's own test: the same picture outside what may move.
                        let still = last.as_ref().is_some_and(|l| {
                            guide.as_ref().is_some_and(|guide| {
                                stitcher.same_content(&l.frame, &sample.frame, guide)
                            })
                        });
                        let same_spot = last.as_ref().is_some_and(|l| {
                            (l.position - sample.position).abs() < 0.5
                                && (l.extent - sample.extent).abs() <= 0.5
                        });
                        if stable && !moving {
                            if same_spot {
                                same_spot_here = same_spot_here.saturating_add(1);
                                still_here = if still {
                                    still_here.saturating_add(1)
                                } else {
                                    1
                                };
                            } else {
                                same_spot_here = 1;
                                still_here = 1;
                            }
                        } else {
                            same_spot_here = 0;
                            still_here = 0;
                        }
                        let can_anchor = stable
                            && !moving
                            && same_spot_here >= 2
                            && taken.as_ref().is_some_and(|t| {
                                (sample.extent - t.extent).abs() > 2.0
                                    && ((sample.position - t.position) - (sample.extent - t.extent))
                                        .abs()
                                        <= 2.5
                            });
                        if still_here >= 2 || can_anchor {
                            try_renew(
                                &mut stitcher,
                                &mut flow,
                                &mut taken,
                                &mut origin,
                                &sample,
                                guide.as_ref(),
                            );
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
                        let now = run_time(clock, hidden);
                        stood = match stood {
                            Some((at, since, looks))
                                if !moving && (at - sample.position).abs() < 0.5 =>
                            {
                                // It stood still and shows something else now: the user may
                                // have scrolled on, and the report is behind. Not for ever:
                                // a picture may change every second.
                                let anew =
                                    named.1 && !still && now.duration_since(named.0) < SHOWN_LATEST;
                                named.1 |= still;
                                if anew {
                                    Some((at, now, 0))
                                } else {
                                    Some((at, since, looks.saturating_add(1)))
                                }
                            }
                            _ => {
                                named = (now, false);
                                Some((sample.position, now, 0))
                            }
                        };
                        let seen = Seen {
                            position: sample.position,
                            extent: sample.extent,
                            stable,
                            moving,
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
                let guide = sample.report.guide(crop);
                // A picture that shows whole but blank may still be loading: it gets its
                // time, by hand too, and is then taken as it is.
                let now = run_time(clock, hidden);
                if blank_since.is_some_and(|since| now.duration_since(since) >= flow.pending_max())
                {
                    stitcher.accept_pending();
                    blank_since = None;
                }
                try_renew(
                    &mut stitcher,
                    &mut flow,
                    &mut taken,
                    &mut origin,
                    sample,
                    guide.as_ref(),
                );
                // The stitcher takes a frame at an unchanged position only to fill in
                // pictures that were loading. With none pending and nothing in doubt, the
                // frame it already has stands if either the page length is unchanged or the
                // pixels outside covers and all shared DOM parts at this view are still
                // unchanged (the page grew strictly below the view, as in an endless feed).
                // Returning `Step::Accepted(t.offset)` directly does not call `stitcher.push`,
                // so the stitcher's noted `extent` is never overwritten (Opus's cause 3).
                // Only a changed picture (or moved/resized DOM part) together with a changed
                // length at `taken.position` is refused with `Step::Lost`.
                let same_at_taken = |t: &Joined| {
                    guide.as_ref().is_some_and(|g| {
                        stitcher.same_content(&t.frame, &sample.frame, g)
                            && !t.guide.parts.iter().any(|q| {
                                g.parts.iter().any(|p| {
                                    p.id == q.id
                                        && ((p.y.start - q.y.start).abs() > 2
                                            || (p.y.end - q.y.end).abs() > 2
                                            || ((p.y.end - p.y.start) - (q.y.end - q.y.start))
                                                .abs()
                                                > 2)
                                })
                            })
                    })
                };
                let again = taken.as_ref().filter(|t| {
                    (t.position - sample.position).abs() < 0.5
                        && stitcher.pending_media().is_empty()
                        && !stitcher.in_doubt()
                        && ((t.extent - sample.extent).abs() <= 2.0 || same_at_taken(t))
                });
                let grown_at_taken = taken.as_ref().is_some_and(|t| {
                    (t.position - sample.position).abs() < 0.5
                        && (t.extent - sample.extent).abs() > 2.0
                        && stitcher.pending_media().is_empty()
                        && !stitcher.in_doubt()
                        && !same_at_taken(t)
                });
                // Above where the picture ends there is nothing to add and nothing is
                // lost, wherever the user looks.
                let behind = taken
                    .as_ref()
                    .filter(|t| sample.position < t.position - 0.5);
                // A window can be behind its report. By hand nobody waits for it for long.
                let stands = stood.filter(|(_, _, looks)| *looks >= SHOWN_LOOKS);
                match stands.map(|(_, since, _)| now.duration_since(since)) {
                    Some(time) if time >= SHOWN_AFTER => stitcher.stood(Stood::Long),
                    Some(time) if time >= SHOWN_BY_HAND && flow.phase() != Phase::Auto => {
                        stitcher.stood(Stood::Moment);
                    }
                    _ => {}
                }
                let step = match (again.or(behind), grown_at_taken, &guide) {
                    (Some(t), _, _) => Step::Accepted(t.offset),
                    (None, true, _) => Step::Lost,
                    (None, false, None) => Step::Invalid,
                    (None, false, Some(guide)) => stitcher.push(&sample.frame, Some(guide.clone())),
                };
                let new = again.is_none() && behind.is_none() && !grown_at_taken;
                #[cfg(test)]
                trace::pushed(guide.as_ref(), step, new);
                // What the stitcher waits for now, this frame included. Only a picture
                // that shows whole is worth waiting for in place; one that is cut off by
                // the view's end needs the next frames, not time.
                // The page's end has no next view, and by hand nobody knows when the next one
                // comes: this one is looked at for as long.
                let blank = whole_and_blank(&stitcher, guide.as_ref(), height)
                    || (stitcher.in_doubt()
                        && (flow.phase() != Phase::Auto || sample.extent - sample.position < 0.5));
                if blank {
                    blank_since.get_or_insert(now);
                } else {
                    blank_since = None;
                }
                match step {
                    Step::Accepted(offset) => {
                        // A retry can still be part of the same wheel step. Measure
                        // the notch only once the join confirms where it landed.
                        if flow.phase() == Phase::Auto
                            && let Some(m) = mover.as_mut()
                        {
                            m.landed(sample.position, sample.extent - sample.position < 0.5);
                        }
                        let reach = u32::try_from(offset)
                            .unwrap_or(u32::MAX)
                            .saturating_add(height);
                        // Looking back by hand uses the old offset (behind).
                        // A new view placed before the last joined one is
                        // different: its report advanced but it added no rows.
                        went_back |= new && reach < joined;
                        joined = joined.max(reach);
                        if first.is_none() {
                            first = Some(sample.frame.clone());
                            origin = Some(sample.position);
                            missed_start =
                                start.is_some_and(|p| (p - sample.position).abs() >= 0.5);
                        }
                        if new && let Some(guide) = guide {
                            taken = Some(Joined {
                                position: sample.position,
                                extent: sample.extent,
                                offset,
                                frame: sample.frame.clone(),
                                guide,
                            });
                        }
                    }
                    // The bar keeps the height that is joined: with a picture that stays at
                    // the view's end the picture ends up to a view short of the limit.
                    Step::Limit | Step::Wait | Step::Lost | Step::Invalid => {}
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
    // Rows that only looked right: the last frame confirms them when its report has stood for
    // long. Else they are left out.
    let now = run_time(clock, hidden);
    if stitcher.in_doubt()
        && let Some(guide) = last.as_ref().and_then(|l| l.report.guide(crop))
        && let Some(sample) = &last
        && stood.is_some_and(|(_, since, looks)| {
            looks >= SHOWN_LOOKS && now.duration_since(since) >= SHOWN_AFTER
        })
    {
        stitcher.stood(Stood::Long);
        if let Step::Accepted(offset) = stitcher.push(&sample.frame, Some(guide.clone())) {
            taken = Some(Joined {
                position: sample.position,
                extent: sample.extent,
                offset,
                frame: sample.frame.clone(),
                guide,
            });
        }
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
    let doubtful = went_back || stitcher.doubtful();
    let (rows, cut) = stitcher.finish_with_cut();
    let left_out = cut > 0
        || (!was_auto
            && last
                .as_ref()
                .zip(taken.as_ref())
                .is_some_and(|(l, t)| l.position - t.position >= 0.5));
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
            // After a collapse, even a smaller position can show new rows
            // nearer the end. A confirmed anchor or join already updated t.
            let collapsed = last.as_ref().zip(taken.as_ref()).is_some_and(|(l, t)| {
                t.extent - l.extent > 2.0
                    && (l.report.at_end() || t.extent - t.position > l.extent - l.position + 2.0)
                    && t.frame != l.frame
            });
            let last_uncertain = need_final_view || turn_from.is_some() || collapsed;
            let missing = match (missed_start, left_out, last_uncertain) {
                (true, true, _) | (true, _, true) => {
                    Some("The first and last parts may be missing")
                }
                (true, _, _) => Some(MISSED_START),
                (_, true, _) => Some(HELD_BACK),
                (_, _, true) => Some(UNCONFIRMED),
                _ => None,
            };
            says(end, missing, doubtful)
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

/// A frame between two reads, and whether the two reads agree.
fn capture(page: &mut dyn Page, start: &mut Option<f64>) -> Result<(Sample, bool, bool), Fail> {
    let before = read(page)?;
    if start.is_none() {
        *start = before.position();
    }
    let frame = page.frame().ok_or(Fail::Gone)?;
    let after = read(page)?;
    if before.rect != after.rect {
        return Err(Fail::Changed);
    }
    let (Some(position), Some(extent)) = (before.position(), before.extent()) else {
        return Err(Fail::Gone);
    };
    let stable = before.same_as(&after);
    let moving = after
        .position()
        .is_none_or(|at| (at - position).abs() >= 0.5);
    Ok((
        Sample {
            report: before,
            frame,
            position,
            extent,
        },
        stable,
        moving,
    ))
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

#[cfg(test)]
mod boundaries {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn only_a_finish_without_another_explanation_reports_doubt() {
        for end in [End::Done, End::Bottom] {
            assert_eq!(says(end, None, false), None);
            assert_eq!(says(end, None, true), Some(DOUBTFUL));
            assert_eq!(says(end, Some(HELD_BACK), true), Some(HELD_BACK));
        }
        assert_eq!(says(End::Early(Why::Lost), None, true), Some(LOST));
        assert_eq!(says(End::Cancelled, None, true), None);
    }

    // A 150 px turn on a page of distinct rows. The frame and both reports
    // see the clock independently, including a turn between the two reports.
    #[derive(PartialEq)]
    enum Change {
        None,
        Cover,
        Timeout,
        EarlierRows,
        Collapse,
    }

    struct Turn<'a> {
        ms: &'a Cell<u64>,
        at: u64,
        done: u64,
        change: Change,
    }

    struct Timer<'a> {
        ms: &'a Cell<u64>,
        start: Instant,
        event: Option<u64>,
        done: u64,
    }

    impl Clock for Timer<'_> {
        fn now(&self) -> Instant {
            self.start + Duration::from_millis(self.ms.get())
        }

        fn wait(&mut self, d: Duration, _: &Receiver<Control>) -> Option<Control> {
            self.ms.set(self.ms.get() + d.as_millis() as u64);
            assert!(self.ms.get() < self.done + 4000);
            if self.event.is_some_and(|at| self.ms.get() >= at) {
                self.event = None;
                return Some(Control::UserScrolled);
            }
            (self.ms.get() >= self.done).then_some(Control::Done)
        }
    }

    impl Page for Turn<'_> {
        fn read(&mut self) -> Result<ScrollReport, ReportError> {
            self.ms.set(self.ms.get() + 3);
            if self.change == Change::Timeout && self.ms.get() >= self.done {
                return Err(ReportError::TimedOut);
            }
            let (top, extent) = if self.change == Change::EarlierRows && self.ms.get() >= 1200 {
                (330., 630.)
            } else if self.change == Change::Collapse && self.ms.get() >= 1200 {
                (100., 100.)
            } else if self.ms.get() >= self.at {
                (150., 600.)
            } else {
                (0., 600.)
            };
            Ok(ScrollReport {
                owner: 1,
                rect: self.crop(),
                percent: top / extent * 100.,
                view: 300. / (extent + 300.) * 100.,
                parts: vec![],
                truncated: false,
            })
        }
        fn frame(&mut self) -> Option<Vec<u8>> {
            let top = if self.change == Change::EarlierRows && self.ms.get() >= 1200 {
                90
            } else if self.change == Change::Collapse && self.ms.get() >= 1200 {
                600
            } else if self.ms.get() >= self.at {
                150
            } else {
                0
            };
            self.ms.set(self.ms.get() + 2);
            Some(
                (top..top + 300)
                    .flat_map(|y| {
                        (0..80).flat_map(move |x| {
                            ((y * 80 + x) as u32).wrapping_mul(2654435761).to_le_bytes()
                        })
                    })
                    .collect(),
            )
        }
        fn crop(&self) -> Rect {
            Rect {
                left: 0,
                top: 0,
                right: 80,
                bottom: 300,
            }
        }
        fn routes(&mut self) -> Routes {
            unreachable!()
        }
        fn scroll(&mut self, _: &ScrollReport, _: Plan) -> Result<(), MoveError> {
            unreachable!()
        }
        fn covered(&mut self) -> bool {
            self.change == Change::Cover && self.ms.get() >= self.done
        }
    }

    fn finish(
        at: u64,
        done: u64,
        event: Option<u64>,
        change: Change,
    ) -> (u32, Option<&'static str>) {
        let ms = Cell::new(0);
        let mut page = Turn {
            ms: &ms,
            at,
            done,
            change,
        };
        let mut clock = Timer {
            ms: &ms,
            start: Instant::now(),
            event,
            done,
        };
        let (_tx, rx) = channel();
        let outcome = run(
            &mut page,
            &mut clock,
            &rx,
            Options {
                auto: false,
                max_height: 3000,
            },
            &mut |_| {},
        );
        assert_eq!(outcome.end, End::Done);
        (outcome.picture.unwrap().size.h, outcome.says)
    }

    #[test]
    fn the_first_turn_cannot_silently_replace_the_start() {
        for at in [150, 250, 350] {
            let (rows, line) = finish(at, 3200, None, Change::None);
            assert!(rows == 450 || line.is_some(), "{at} ms: {rows} rows");
        }
    }

    #[test]
    fn done_between_samples_joins_the_last_turn() {
        for done in [610, 620, 630, 640, 650] {
            assert_eq!(
                finish(600, done, None, Change::None),
                (450, None),
                "{done} ms"
            );
        }
    }

    #[test]
    fn done_with_a_turn_still_in_flight_or_hidden_needs_confirmation() {
        let (rows, line) = finish(800, 630, Some(580), Change::None);
        assert!(rows == 450 || line.is_some());
        assert!(finish(600, 620, None, Change::Cover).1.is_some());
        assert!(finish(600, 620, None, Change::Timeout).1.is_some());
        assert_eq!(finish(9000, 620, None, Change::None), (300, None));
    }

    #[test]
    fn a_collapse_can_move_the_end_behind_the_last_joined_position() {
        // The last 300 rows now start at 100. We only have rows 0..450
        // of the old page, so the end is missing despite 150 > 100.
        let (rows, line) = finish(600, 3800, None, Change::Collapse);
        assert!(line.is_some(), "only {rows} rows after the collapse");
    }

    #[test]
    fn a_forward_report_matching_earlier_rows_is_not_a_confirmed_finish() {
        let (rows, line) = finish(600, 3800, None, Change::EarlierRows);
        assert!(line.is_some(), "only {rows} rows after two turns");
    }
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
    picked_position: Option<f64>,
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
    fn picked_position(&self) -> Option<f64> {
        self.picked_position
    }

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
        picked_position: first.position(),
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
        says = ?outcome.says,
        rows = outcome.picture.as_ref().map_or(0, |p| p.size.h),
        "scroll: ended"
    );
    outcome
}

#[cfg(test)]
mod hidden;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trace;
