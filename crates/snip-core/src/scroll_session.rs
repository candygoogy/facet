//! One scrolling capture, off the UI thread: reads the part's scroll report, takes frames,
//! moves the page as [`ScrollFlow`] says, feeds the stitcher and hands back one tall picture.
//!
//! [`run`] is the loop itself, written against [`Page`] and [`Clock`] so tests drive it with
//! a made-up page and a fake clock. [`start`] runs it on a thread of its own against the
//! real screen ([`LivePage`]). The run stops early only when it cannot know which place of
//! the page it sees; the rows joined so far stay, and the reason goes with them.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use snip_capture::scroll_aim::{NoAim, aim};
use snip_capture::scroll_areas::{MIN_WIDTH, NoArea, ScrollArea, look, min_frame_height};
use snip_capture::scroll_frames::MonitorFrames;
use snip_capture::scroll_move::{
    MessageWheel, MoveError, Mover, PartWindow, Percent, Plan, Route, Routes, Wheel, choose,
    timed_scroll, times_the_exact_route,
};
use snip_capture::scroll_report::{ReportError, ScrollOwner, ScrollReader, ScrollReport};
use snip_geometry::{Bitmap, Monitor, Rect, Size};
use snip_stitch::{Guide, Step, Stitcher, Stood};
use tracing::{error, info, warn};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::scroll_flow::{Command, End, Input, Policy, ScrollFlow, Seen, Why};

/// The one-line messages of a scrolling capture.
pub(crate) const NOT_OFFERED: &str = "This part can\u{2019}t be captured by scrolling";
pub(crate) const AT_END: &str =
    "This part is already at the end. Scroll up to where the capture should begin";
pub(crate) const NEAR_LIMIT: &str = "Almost at the maximum height";
pub(crate) const AT_LIMIT: &str = "Reached the maximum height";
pub(crate) const BEFORE_LIMIT: &str =
    "Stopped before the maximum height: the next part would not fit";
pub(crate) const LOST: &str = "Couldn\u{2019}t line up the next part. Kept the part before it";
pub(crate) const CHANGED: &str = "The page changed while scrolling. Kept the part before it";
pub(crate) const HELD_BACK: &str = "The last part was hidden or still loading and was left out";
const MISSED_START: &str = "The page moved before the first part was captured";
const UNCONFIRMED: &str = "Couldn\u{2019}t check the last part. It may be missing";
const DOUBTFUL: &str = "The page changed while scrolling. Some parts may look wrong";
pub(crate) const NO_ROUTE: &str = "Facet can\u{2019}t scroll this part";
pub(crate) const OVERLAID: &str = "Something else on the page lies over this part";
const STOPPED: &str = "Facet couldn\u{2019}t scroll any further. Kept the part before it";
/// Also when the page jumped by itself: the two can look the same.
const USER_SCROLLED: &str = "The page was scrolled. Kept the part before it";
const SCROLLED_NOTHING: &str = "The page was scrolled. Nothing was captured";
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

/// From this share of the maximum height on, the user is told once.
const NEAR_LIMIT_SHARE: f64 = 0.9;
/// Reads tried in a row before the app counts as too slow.
const READ_TRIES: u8 = 2;
/// How long a window may be behind the page's report, and how often it must have been seen
/// in that time, before a frame that does not fit the report is believed.
const SHOWN_AFTER: Duration = Duration::from_secs(2);
/// A picture that changes meanwhile begins that time anew, until this much has gone by.
const SHOWN_LATEST: Duration = Duration::from_secs(6);
const SHOWN_AT_DONE: Duration = Duration::from_millis(500);
/// How long Done waits for what the page shows since the last join to stand still: something
/// that plays never does.
const MORE_AT_DONE: Duration = Duration::from_secs(1);
const SHOWN_LOOKS: u8 = 5;
/// How long an app may go on answering no report in time before the run ends: a busy one
/// needs a moment, and nothing is joined meanwhile.
const ANSWER_WAIT: Duration = Duration::from_secs(3);
/// How long a program that does not answer at Start is asked again before the run is
/// refused, and how often.
const PART_WAIT: Duration = Duration::from_secs(2);
const PART_GAP: Duration = Duration::from_millis(100);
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

/// What a running session tells the UI thread.
#[derive(Debug)]
pub(crate) enum ScrollEvent {
    /// The run has its part: the bar and border go round `crop`.
    Started {
        /// The rectangle being captured, physical screen pixels.
        crop: Rect,
    },
    /// Rows joined so far and the view's position on the page.
    Progress {
        /// The picture's height so far, physical pixels.
        height: u32,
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
    /// The tallest picture, physical pixels (`[screenshots] scroll_max_height`).
    pub max_height: u32,
}

/// Live status for a bar that supports hand scrolling. The existing bar
/// uses only ScrollEvent. Both receive the stop reason in ScrollEvent::Ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Status {
    Following,
    Lost,
    AtEnd,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Progress {
    pub height: u32,
    /// Relative to the picture's first row. Can be negative above the start.
    pub view_top: i64,
    pub status: Status,
    pub automatic: bool,
}

pub(crate) struct Tracking {
    /// Set before Start and toggle during the run. User input turns it off.
    pub automatic: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub update: Box<dyn Fn(Progress) + Send>,
}

impl Tracking {
    fn automatic(&self) -> bool {
        self.automatic.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn take_over(&self) {
        self.automatic
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }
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
        End::Early(Why::CannotScroll) => Some(STOPPED),
        End::Early(Why::UserScrolled) => Some(USER_SCROLLED),
        End::Early(Why::AtEnd) => Some(AT_END),
    }
}

/// One capture between two reports.
struct Sample {
    report: ScrollReport,
    frame: Vec<u8>,
    position: f64,
    extent: f64,
    /// The position read on the other side of the frame. Only comparable
    /// when the range and the owner stayed the same.
    after: Option<f64>,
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

/// Move towards the target. Consecutive moves back have no push between
/// them, so measure where the previous step landed before planning another.
fn move_page(
    page: &mut dyn Page,
    mover: &mut Option<Mover>,
    flow: &mut ScrollFlow,
    sample: Option<&Sample>,
    target: f64,
    height: u32,
) -> Result<(), MoveError> {
    let sample = sample.ok_or(MoveError::NoRoute)?;
    if mover.is_none() {
        let routes = page.routes();
        match choose(routes) {
            Some(route) => {
                info!(?route, "scroll: route chosen");
                if route == Route::WheelMessage {
                    flow.tries_the_wheel();
                }
                *mover = Some(Mover::new(route));
            }
            // The exact route is still being timed and nothing else moves this part: no
            // move yet. The flow asks again.
            None if routes.percent == Percent::Trying => return Ok(()),
            None => return Err(MoveError::NoRoute),
        }
    }
    let m = mover.as_mut().ok_or(MoveError::NoRoute)?;
    m.landed(sample.position, sample.extent - sample.position < 0.5);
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

/// Whether the page, where the last view was joined, shows something else by now: a picture
/// that loaded, say. Two equal frames bring it into the picture ([`try_renew`]).
fn shows_more(stitcher: &Stitcher, taken: Option<&Joined>, last: Option<&Sample>) -> bool {
    taken.zip(last).is_some_and(|(t, l)| {
        (t.position - l.position).abs() < 0.5
            && (t.extent - l.extent).abs() <= 2.0
            && !stitcher.same_content(&t.frame, &l.frame, &t.guide)
    })
}

/// Accept a measured position only near a report on the same layout. Do
/// not transfer every reported rectangle to a frame from another instant:
/// move only shared parts demonstrably travelling with the page, keep fixed
/// parts fixed, and leave an ambiguous layout for the next sample.
fn motion_guide(
    previous: &Joined,
    sample: &Sample,
    guide: Option<&Guide>,
    width: u32,
    height: u32,
) -> Option<(usize, Guide)> {
    let guide = guide?;
    let after = sample.after?;
    let reported = sample.position - previous.position;
    if height < 192
        || (sample.extent - previous.extent).abs() >= 0.5
        || reported.max(after - previous.position) < 1.
    {
        return None;
    }
    let shift = snip_stitch::measured_shift(width as usize, &previous.frame, &sample.frame)?;
    let position = previous.position + shift as f64;
    let error = position - sample.position;
    let aligned = error.abs() < 0.5;
    // Tiny shifts are poor evidence around gutters and sticky bars. Let the
    // normal landing check take the last couple of lines.
    if shift < 48
        || (!aligned && shift < height as usize / 8)
        || position > guide.extent + 0.5
        || error.abs().min((position - after).abs()) > f64::from(height) / 8.
    {
        return None;
    }
    let mut measured = guide.clone();
    if !aligned {
        if reported < 3. || after < sample.position + 0.5 {
            return None;
        }
        // A newly appearing part can be fixed. Don't infer its bounds.
        measured.parts.retain_mut(|p| {
            let Some(q) = previous.guide.parts.iter().find(|q| q.id == p.id) else {
                return false;
            };
            let dy = f64::from(q.y.start - p.y.start);
            if (dy - reported).abs() <= 1. && q.y.len() == p.y.len() {
                p.y = q.y.start - shift as i32..q.y.end - shift as i32;
                true
            } else {
                q.y == p.y
            }
        });
    }
    measured.position = position.min(guide.extent);
    Some((shift, measured))
}

/// Only for pacing: a small band that changes in the very same rows on
/// successive stationary captures can be a playing box omitted by the app.
/// Never mask these pixels for a join, a renewal or a Done check.
fn activity_band(width: u32, a: &[u8], b: &[u8]) -> Option<(usize, usize)> {
    let stride = width as usize * 4;
    if width < 64 || a.len() != b.len() {
        return None;
    }
    let mut rows = a
        .chunks_exact(stride)
        .zip(b.chunks_exact(stride))
        .enumerate();
    let (first, _) = rows.find(|(_, (x, y))| x != y)?;
    let (last, _) = rows.rfind(|(_, (x, y))| x != y)?;
    (last - first < a.len() / stride / 2).then_some((first, last))
}

/// Runs one scrolling capture to its end. `emit` gets the progress; the outcome is
/// returned (and not emitted).
#[cfg(test)]
fn run(
    page: &mut dyn Page,
    clock: &mut dyn Clock,
    controls: &Receiver<Control>,
    options: Options,
    emit: &mut dyn FnMut(ScrollEvent),
) -> Outcome {
    run_tracked(page, clock, controls, options, emit, None)
}

fn run_tracked(
    page: &mut dyn Page,
    clock: &mut dyn Clock,
    controls: &Receiver<Control>,
    options: Options,
    emit: &mut dyn FnMut(ScrollEvent),
    tracking: Option<&Tracking>,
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
    let mut flow = ScrollFlow::new(Policy::new(height), clock.now());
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
    let mut shown = (0u32, 0u32, 0u32);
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
    let mut input = Input::Tick;
    // Done may need one more look at unconfirmed rows.
    let mut leaving: Option<Instant> = None;
    let mut need_final_view = false;
    let mut frame_started = clock.now();
    let mut activity = None;
    let mut manual = false;
    let mut reported = None;
    let mut hand_turn = None;
    let mut frame_no = 0_u64;
    let mut sent = 0_u64;
    let end = loop {
        let now = run_time(clock, hidden);
        if let Some(tracker) = tracking {
            if input == Input::UserScrolled && leaving.is_none() {
                tracker.take_over();
                hand_turn = last.as_ref().map(|l| l.position);
                input = Input::Tick;
            }
            let by_hand = !tracker.automatic();
            if manual != by_hand && leaving.is_none() {
                manual = by_hand;
                flow.manual(now, manual);
                held = None;
                mover = None;
                // The old command may have been computed for the other mode.
                if matches!(input, Input::Pushed { .. }) {
                    input = Input::Tick;
                }
            }
        }
        let more = || shows_more(&stitcher, taken.as_ref(), last.as_ref());
        let mut leave = |input: Input, halted: bool| {
            if input == Input::Done
                && !halted
                && (manual || stitcher.in_doubt() || more())
                && leaving.is_none()
            {
                // Done can arrive just before the next sample. Go through the
                // usual cover, rectangle and frame checks once more, even if
                // the previous view was already joined.
                leaving = Some(clock.now());
                need_final_view |= manual;
                if covered_since.is_some() {
                    return Input::Done;
                }
                return Input::Confirm;
            }
            // Whatever ends that look, Done was said: the picture is kept. (The bar may be gone
            // by then, which reads as Cancel.)
            if let Some(since) = leaving {
                let waited = clock.now().duration_since(since);
                if halted
                    || matches!(input, Input::Cancel | Input::UserScrolled)
                    || waited >= SHOWN_AFTER * 5 / 4
                    || (!need_final_view
                        && !stitcher.in_doubt()
                        && (!more() || waited >= MORE_AT_DONE))
                {
                    return Input::Done;
                }
                if input == Input::Done {
                    return Input::Tick;
                }
            }
            input
        };
        let control_input = |control| match control {
            Control::UserScrolled => Input::UserScrolled,
            Control::Done | Control::Halt => Input::Done,
            Control::Cancel => Input::Cancel,
        };
        let mut command = flow.on(now, leave(input, halted));
        // Where the view is on the page, for the preview rail: told again when it has
        // moved by a four-hundredth of the page.
        let (top, total) = last.as_ref().map_or((0, 0), |l| {
            (
                l.position.round() as u32,
                (l.extent.round() as u32).saturating_add(height),
            )
        });
        let notch = top / (total / 400).max(1);
        if command != Command::Push && (joined, notch, total) != shown {
            shown = (joined, notch, total);
            emit(ScrollEvent::Progress {
                height: joined,
                from: origin.map_or(top, |o| o.round() as u32),
                top,
                total,
            });
        }
        if command != Command::Push
            && sent != frame_no
            && let (Some(tracker), Some(view)) = (tracking, last.as_ref())
        {
            sent = frame_no;
            let at_end = view.report.at_end()
                && same_spot_here >= 2
                && taken
                    .as_ref()
                    .is_some_and(|t| (view.position - t.position).abs() < 0.5)
                && !stitcher.in_doubt()
                && stitcher.pending_media().is_empty();
            let status = if flow.lost_place() {
                Status::Lost
            } else if at_end {
                Status::AtEnd
            } else {
                Status::Following
            };
            let update = Progress {
                height: joined,
                view_top: taken.as_ref().map_or(0, |t| {
                    t.offset as i64 + (view.position - t.position).round() as i64
                }),
                status,
                automatic: !manual,
            };
            if reported != Some(update) {
                (tracker.update)(update);
                reported = Some(update);
            }
        }
        // Check after reporting progress so a wheel turn that arrived with the
        // update can still stop the next move.
        if !matches!(command, Command::Push | Command::End(_))
            && let Ok(control) = controls.try_recv()
        {
            halted |= control == Control::Halt;
            if control == Control::UserScrolled && tracking.is_some() {
                input = Input::UserScrolled;
                continue;
            }
            command = flow.on(now, leave(control_input(control), halted));
        }
        if leaving.is_some() {
            // No unfinished wheel step should delay the last look after Done.
            mover = None;
            held = None;
        }
        input = match command {
            Command::End(end) => break end,
            Command::Wait(mut d) => {
                if matches!(input, Input::Seen(_))
                    && (manual || flow.following())
                    && width >= 64
                    && height >= 192
                {
                    // Start-to-start cadence. Never queue old frames behind a slow read.
                    d = d.min(
                        Duration::from_millis(33)
                            .saturating_sub(clock.now().duration_since(frame_started)),
                    );
                }
                match clock.wait(d, controls) {
                    Some(control) => {
                        halted |= control == Control::Halt;
                        control_input(control)
                    }
                    None => Input::Tick,
                }
            }
            Command::Capture => {
                // A move that was held back goes first, when a place to aim at is free.
                let mut blocked = false;
                let mut key = false;
                if let Some(target) = held.take() {
                    match move_page(page, &mut mover, &mut flow, last.as_ref(), target, height) {
                        Ok(()) => {}
                        Err(why @ (MoveError::Covered | MoveError::KeyHeld)) => {
                            held = Some(target);
                            blocked = true;
                            key = why == MoveError::KeyHeld;
                        }
                        Err(why) => {
                            info!(?why, "scroll: cannot move the page");
                            break End::Early(Why::CannotScroll);
                        }
                    }
                }
                if !key {
                    key_since = None;
                    told_key = false;
                }
                if key && !page.covered() {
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
                    if waited >= COVER_WAIT {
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
                    frame_started = began;
                    // Facet has moved nothing yet and its first turn is on its way.
                    let tried = joined <= height && mover.is_some();
                    let (sample, stable, moving) = match capture(page, &mut start) {
                        Ok(captured) => captured,
                        Err(Fail::Changed)
                            if tried
                                && page
                                    .read()
                                    .is_ok_and(|now| carried(stands_at, last.as_ref(), &now)) =>
                        {
                            info!("scroll: the turn moved the part, not what is in it");
                            break End::Early(Why::CannotScroll);
                        }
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
                    if tried && carried(stands_at, last.as_ref(), &sample.report) {
                        info!("scroll: the turn moved the part, not what is in it");
                        break End::Early(Why::CannotScroll);
                    }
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
                        frame_no += 1;
                        if hand_turn.is_some_and(|p| (p - sample.position).abs() >= 0.5) {
                            hand_turn = None;
                        }
                        if leaving.is_some() {
                            need_final_view = moving
                                || (manual
                                    && (hand_turn.is_some()
                                        || leaving.is_some_and(|at| {
                                            clock.now().duration_since(at)
                                                < Duration::from_millis(150)
                                        })
                                        || !stable
                                        || taken
                                            .as_ref()
                                            .is_none_or(|t| sample.position - t.position >= 0.5)));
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
                        #[cfg(test)]
                        trace::seen(&sample, stable, still);
                        if (manual
                            || (flow.following()
                                && mover
                                    .as_ref()
                                    .is_some_and(|m| m.route() == Route::WheelMessage)))
                            && let Some(previous) = taken.as_mut()
                            && let Some((shift, measured)) =
                                motion_guide(previous, &sample, guide.as_ref(), width, height)
                        {
                            match stitcher.push_moving(&sample.frame, measured.clone(), shift) {
                                Step::Accepted(offset) => {
                                    #[cfg(test)]
                                    trace::pushed(Some(&measured), Step::Accepted(offset), true);
                                    flow.extended(
                                        run_time(clock, hidden),
                                        measured.position,
                                        offset,
                                    );
                                    joined = joined.max((offset as u32).saturating_add(height));
                                    previous.position = measured.position;
                                    previous.offset = offset;
                                    previous.guide = measured;
                                    previous.frame.clone_from(&sample.frame);
                                    if !told_near
                                        && f64::from(joined) >= f64::from(limit) * NEAR_LIMIT_SHARE
                                    {
                                        told_near = true;
                                        emit(ScrollEvent::Say(NEAR_LIMIT));
                                    }
                                }
                                Step::Limit => break End::Limit,
                                Step::Invalid => break End::Early(Why::Changed),
                                Step::Wait | Step::Lost => {}
                            }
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
                        let band = last
                            .as_ref()
                            .filter(|_| stable && same_spot && !still)
                            .and_then(|l| activity_band(width, &l.frame, &sample.frame));
                        let playing = band.is_some() && band == activity;
                        activity = band;
                        let seen = Seen {
                            position: sample.position,
                            extent: sample.extent,
                            stable,
                            moving,
                            still: still || playing,
                        };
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
                // time and is then taken as it is.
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
                // A step back can overshoot the last join. If the page changed length,
                // reusing its offset skips a view that may show newly inserted rows.
                let behind = taken
                    .as_ref()
                    .filter(|t| sample.position < t.position - 0.5);
                went_back |= behind.is_some_and(|t| (sample.extent - t.extent).abs() > 2.0);
                let stands = stood.filter(|(_, _, looks)| *looks >= SHOWN_LOOKS);
                match stands.map(|(_, since, _)| now.duration_since(since)) {
                    Some(time) if time >= SHOWN_AFTER => stitcher.stood(Stood::Long),
                    Some(time) if time >= SHOWN_AT_DONE && leaving.is_some() => {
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
                // At Done or the page's end there is no next view to confirm these rows.
                let blank = whole_and_blank(&stitcher, guide.as_ref(), height)
                    || (stitcher.in_doubt()
                        && (leaving.is_some() || sample.extent - sample.position < 0.5));
                if blank {
                    blank_since.get_or_insert(now);
                } else {
                    blank_since = None;
                }
                match step {
                    Step::Accepted(offset) => {
                        // A retry can still be part of the same wheel step. Measure
                        // the notch only once the join confirms where it landed.
                        if let Some(m) = mover.as_mut() {
                            m.landed(sample.position, sample.extent - sample.position < 0.5);
                        }
                        let reach = u32::try_from(offset)
                            .unwrap_or(u32::MAX)
                            .saturating_add(height);
                        // A new view placed before the last join added no rows.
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
                if tracking.is_some_and(|t| !t.automatic()) {
                    input = Input::Tick;
                    continue;
                }
                // The flow moves on with pictures still blank only when their time is
                // over: what showed whole is taken as it is before it leaves the view.
                if !stitcher.pending_media().is_empty() {
                    stitcher.accept_pending();
                }
                match move_page(page, &mut mover, &mut flow, last.as_ref(), target, height) {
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
                        info!(?why, "scroll: cannot move the page");
                        break End::Early(Why::CannotScroll);
                    }
                }
            }
        };
    };
    // Esc during the very last frame, before anyone looked for it again.
    let cancelled =
        leaving.is_none() && end != End::Done && controls.try_iter().any(|c| c == Control::Cancel);
    let end = if cancelled { End::Cancelled } else { end };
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
    let left_out = cut > 0;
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
                End::Early(Why::UserScrolled) => SCROLLED_NOTHING,
                End::Early(Why::Covered) => COVERED_NOTHING,
                _ => NOTHING,
            })
        } else if short || no_memory {
            Some(SHORT_OF_MEMORY)
        } else if halted {
            Some(HALTED)
        } else if gone {
            Some(GONE)
        } else if joined <= height && matches!(end, End::Early(Why::CannotScroll | Why::Lost)) {
            Some(NO_ROUTE)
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
            let last_uncertain = need_final_view || collapsed || flow.lost_place();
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
            after: after.position().filter(|_| {
                before.owner == after.owner
                    && after.extent().is_some_and(|e| (e - extent).abs() < 0.5)
            }),
            report: before,
            frame,
            position,
            extent,
        },
        stable,
        moving,
    ))
}

/// Whether a turn moved the part as a whole and nothing in it: what lies round it took the
/// turn, as it does over a box that only says that it scrolls. `was`: where the part stood.
fn carried(was: Option<Rect>, last: Option<&Sample>, now: &ScrollReport) -> bool {
    was.zip(last).is_some_and(|(was, last)| {
        was.top != now.rect.top
            && (was.left, was.right) == (now.rect.left, now.rect.right)
            && now
                .position()
                .is_some_and(|at| (at - last.position).abs() < 0.5)
    })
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
    area: ScrollArea,
    scale_percent: u32,
    /// Where wheel messages go: a place the page said the part holds ([`aim`]).
    wheel: Option<MessageWheel>,
    /// Where the part stood when the last notches were sent, and whether a report since
    /// then has shown it anywhere else.
    wheel_from: Option<f64>,
    wheel_moved: bool,
    /// The window that shows the part, to see what lies over it.
    window: Option<PartWindow>,
    percent: Percent,
    /// The call that times the exact route, while it has not returned.
    timing: Option<Receiver<Duration>>,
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
        // A run that began by hand may ask for its first automatic step later.
        if self.percent == Percent::NotTimed && self.wheel.is_none() {
            self.timing = Some(timed_scroll(self.area));
            self.percent = Percent::Trying;
        }
        if let Some(timing) = &self.timing {
            match timing.try_recv() {
                Ok(took) => {
                    info!(
                        ms = took.as_millis() as u64,
                        "scroll: the exact route timed"
                    );
                    self.percent = Percent::Took(took);
                    self.timing = None;
                }
                // The call failed, or the part is gone: the exact route is not taken.
                Err(TryRecvError::Disconnected) => {
                    self.percent = Percent::Took(Duration::MAX);
                    self.timing = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        Routes {
            percent: self.percent,
            wheel_message: self.wheel.is_some(),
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
                // No report since the last notches has shown the part anywhere else: they
                // went to something else under that place (a scrolling box inside the page
                // that has come there since). Another place, then, and none is no turn.
                if notches != 0 && self.wheel_from.is_some() && !self.wheel_moved {
                    let found = self.aim_anew();
                    info!(
                        found,
                        "scroll: the notches moved nothing; looked for another place"
                    );
                    if !found {
                        return Err(MoveError::NoRoute);
                    }
                }
                let mut sent = self.send(notches);
                if sent == Err(MoveError::Covered) && !self.covered() && self.aim_anew() {
                    sent = self.send(notches);
                }
                if sent.is_ok() && notches != 0 {
                    self.wheel_from = report.position();
                    self.wheel_moved = false;
                }
                sent
            }
        }
    }

    fn covered(&mut self) -> bool {
        self.window.is_some_and(|w| w.covered(self.crop))
    }
}

impl<F: FrameSource> LivePage<F> {
    fn send(&mut self, notches: i32) -> Result<(), MoveError> {
        self.wheel
            .as_mut()
            .map_or(Err(MoveError::NoRoute), |wheel| wheel.send(notches))
    }

    /// Looks for a place to aim at as the page is now: another one than the one in use, or
    /// that one again when the page still says that it is the part's. Whether there is one.
    fn aim_anew(&mut self) -> bool {
        let (Some(wheel), Some(window)) = (self.wheel, self.window) else {
            return false;
        };
        let Ok(now) = self.reader.owner(&self.area) else {
            return false;
        };
        let ask = |but| aim(&now, self.crop, but, self.scale_percent);
        let found = ask(Some(wheel.point()))
            .or_else(|_| ask(None))
            .ok()
            .and_then(|at| MessageWheel::at(at, self.owner.pid, window));
        if found.is_some() {
            self.wheel = found;
        }
        found.is_some()
    }
}

/// The rectangle to capture: exactly the `frame` the user started with as long as all of it
/// still `shows`; else what is left of it in the part as it is listed `anew`. `None` when that
/// is lower or narrower than what Facet can scroll.
pub(crate) fn crop_for(
    shows: Rect,
    frame: Rect,
    scale_percent: u32,
    anew: impl FnOnce() -> Option<Rect>,
) -> Option<Rect> {
    let crop = if shows.intersect(&frame) == Some(frame) {
        frame
    } else {
        anew()?.intersect(&frame)?
    };
    (crop.width() >= MIN_WIDTH && crop.height() >= min_frame_height(scale_percent)).then_some(crop)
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

/// What [`start`] needs: the area that was picked, the frame round what to capture of it,
/// the monitor that lies on and the renderer's device.
pub(crate) struct Pick {
    /// The area as it was listed. The run scrolls this one or none.
    pub area: ScrollArea,
    /// The frame at Start, physical pixels on the virtual desktop.
    pub frame: Rect,
    /// The monitor that holds it.
    pub monitor: Monitor,
    /// The renderer's device: the frames get a device of their own on its graphics card.
    pub device: ID3D11Device,
}

/// Starts a scrolling capture of `pick.area` inside `pick.frame`. Every event,
/// the end included, goes to `sink` from the session's thread. `None` when the thread
/// could not be started.
pub(crate) fn start(
    pick: Pick,
    options: Options,
    sink: impl Fn(ScrollEvent) + Send + 'static,
) -> Option<Session> {
    start_tracking(pick, options, sink, None)
}

/// Start with the live bar's tracking channel. Without it, preserve the
/// current automatic bar's stop-on-input contract.
pub(crate) fn start_tracking(
    pick: Pick,
    options: Options,
    sink: impl Fn(ScrollEvent) + Send + 'static,
    tracking: Option<Tracking>,
) -> Option<Session> {
    let (controls, rx) = channel();
    std::thread::Builder::new()
        .name("snip-scroll".into())
        .spawn(move || {
            // SAFETY: COM for this new thread, left again below when it was entered.
            let entered = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            // Whatever happens in there, the end is told: the App stays busy, and Esc and
            // Enter stay taken, until it hears it.
            let outcome = guarded(|| live(pick, options, &rx, &sink, tracking.as_ref()));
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
    tracking: Option<&Tracking>,
) -> Outcome {
    let Pick {
        area,
        frame,
        monitor,
        device,
    } = pick;
    // Only what the monitor shows can be captured: a part that reaches past its edge is
    // taken as far as it shows.
    let Some(frame) = frame.intersect(&monitor.bounds) else {
        return refused(Refusal::OffScreen, &area, Duration::ZERO);
    };
    live_with(
        area,
        frame,
        monitor.scale_percent,
        |crop| MonitorFrames::new(&device, monitor, crop),
        (options, tracking),
        controls,
        sink,
    )
}

/// Why a run did not begin, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// The area itself: gone, or its program did not answer.
    Area(NoArea),
    /// The area is there, but its report could not be read.
    Report(ReportError),
    /// The report names no range or no position.
    NoRange,
    /// The frame lies on no monitor.
    OffScreen,
    /// What the frame shows of the area now is too small to scroll.
    TooSmall,
    /// The monitor gives no pictures.
    NoFrames,
    /// The area is at its end.
    AtEnd,
    /// There is no place in it where a wheel turn would surely be its own.
    NoPlace(NoAim),
}

/// The outcome of a run that did not begin, with its reason in the log: sizes, places and
/// times only.
fn refused(why: Refusal, area: &ScrollArea, took: Duration) -> Outcome {
    info!(
        ?why,
        ms = took.as_millis() as u64,
        width = area.rect.width(),
        height = area.rect.height(),
        percent = area.percent,
        view = area.view,
        depth = area.depth,
        "scroll: refused"
    );
    let (end, says) = match why {
        Refusal::AtEnd => (Why::AtEnd, AT_END),
        Refusal::Area(NoArea::TimedOut) | Refusal::Report(ReportError::TimedOut) => {
            (Why::Changed, TOO_SLOW_NOTHING)
        }
        Refusal::NoPlace(NoAim::Covered) => (Why::CannotScroll, OVERLAID),
        Refusal::NoPlace(NoAim::Silent) => (Why::CannotScroll, TOO_SLOW_NOTHING),
        Refusal::NoPlace(_) => (Why::CannotScroll, NO_ROUTE),
        _ => (Why::Changed, NOT_OFFERED),
    };
    Outcome {
        end: End::Early(end),
        picture: None,
        says: Some(says),
    }
}

/// The area that was picked, found again by its window and identity, with its report now.
fn find(reader: &ScrollReader, area: &ScrollArea) -> Result<(ScrollOwner, ScrollReport), Refusal> {
    let owner = reader.owner(area).map_err(Refusal::Area)?;
    let first = reader
        .read(
            &owner,
            Instant::now() + snip_capture::scroll_report::READ_DEADLINE,
        )
        .map_err(Refusal::Report)?;
    if first.position().is_none() {
        return Err(Refusal::NoRange);
    }
    Ok((owner, first))
}

/// Whether asking again can help: the program was busy. An area that is gone or scrolls no
/// more does not come back as the same one.
fn asked_again(why: Refusal) -> bool {
    matches!(
        why,
        Refusal::Area(NoArea::TimedOut | NoArea::Unavailable)
            | Refusal::Report(ReportError::TimedOut | ReportError::Unavailable)
    )
}

/// [`live`] with the frames from `frames`, which is given the rectangle to capture: the
/// monitor's capture in the product, the window's own picture on a desktop that is not
/// shown.
fn live_with<F: FrameSource>(
    area: ScrollArea,
    frame: Rect,
    scale_percent: u32,
    frames: impl FnOnce(Rect) -> Option<F>,
    (options, tracking): (Options, Option<&Tracking>),
    controls: &Receiver<Control>,
    sink: &dyn Fn(ScrollEvent),
) -> Outcome {
    let looking = Instant::now();
    let Ok(reader) = ScrollReader::new() else {
        return refused(Refusal::Area(NoArea::Unavailable), &area, looking.elapsed());
    };
    let (owner, first) = loop {
        match find(&reader, &area) {
            Ok(found) => break found,
            Err(why) if !asked_again(why) || looking.elapsed() >= PART_WAIT => {
                return refused(why, &area, looking.elapsed());
            }
            Err(_) => {}
        }
        // Nothing shows yet, but Esc already ends it.
        match controls.recv_timeout(PART_GAP) {
            Err(RecvTimeoutError::Timeout) | Ok(Control::UserScrolled) => {}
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
    // Not where it was listed, but what shows of it now: a pane may have opened beside it or
    // the box it lies in may have shrunk since.
    let shows = owner.shows().and_then(|r| r.intersect(&first.rect));
    let now = ScrollArea {
        rect: shows.unwrap_or(first.rect),
        percent: first.percent,
        view: first.view,
        ..area
    };
    let anew = || {
        let areas = look(area.window, scale_percent).areas.ok()?;
        let same = |a: &&ScrollArea| (a.owner, a.pid) == (area.owner, area.pid);
        areas.iter().find(same).map(|a| a.rect)
    };
    let Some(crop) = shows.and_then(|r| crop_for(r, frame, scale_percent, anew)) else {
        return refused(Refusal::TooSmall, &now, looking.elapsed());
    };
    if first.at_end() {
        return refused(Refusal::AtEnd, &now, looking.elapsed());
    }
    let Some(frames) = frames(crop) else {
        return refused(Refusal::NoFrames, &now, looking.elapsed());
    };
    // Wheel messages only ever go to the picked window, and in it only where the page itself
    // says that the part lies. Without such a place nothing is moved.
    let window = PartWindow::of(area.window);
    let asked = Instant::now();
    let at = match aim(&owner, crop, None, scale_percent) {
        Ok(at) => at,
        Err(why) => return refused(Refusal::NoPlace(why), &now, looking.elapsed()),
    };
    let wheel = window.and_then(|window| MessageWheel::at(at, owner.pid, window));
    let aimed = asked.elapsed();
    // Wheel messages move the part wherever its window takes them, and the exact route is
    // then neither timed nor used: the call that times it cuts a move under way short and
    // brings the window to the front. Only a part that nothing else moves is timed, from
    // here, so that by the first move the run knows whether the exact route is fast. That
    // call cannot be called back: should the run end or the user take the page within its
    // two seconds, it still arrives (it moves nothing on a page at rest).
    let timing = (tracking.is_none_or(Tracking::automatic)
        && times_the_exact_route(usize::from(wheel.is_some())))
    .then(|| timed_scroll(area));
    let mut page = LivePage {
        picked_position: first.position(),
        reader,
        owner,
        frames,
        crop,
        area,
        scale_percent,
        wheel,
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
        whole = crop == frame,
        across = at.x - crop.left,
        down = at.y - crop.top,
        aim_ms = aimed.as_millis() as u64,
        ms = looking.elapsed().as_millis() as u64,
        wheel = page.wheel.is_some(),
        "scroll: started"
    );
    sink(ScrollEvent::Started { crop });
    let outcome = run_tracked(
        &mut page,
        &mut Real,
        controls,
        options,
        &mut |e| sink(e),
        tracking,
    );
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
