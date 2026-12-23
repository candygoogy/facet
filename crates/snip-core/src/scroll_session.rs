//! One scrolling capture, off the UI thread: reads the part's scroll report, takes frames,
//! moves the page as [`ScrollFlow`] says, feeds the stitcher and hands back one tall picture.
//!
//! [`run`] is the loop itself, written against [`Page`] and [`Clock`] so tests drive it with
//! a made-up page and a fake clock. [`start`] runs it on a thread of its own against the
//! real screen ([`LivePage`]). Never a wrong picture: every doubt ends the run early with the
//! rows joined so far, and the reason goes with them.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use snip_capture::scroll_frames::MonitorFrames;
use snip_capture::scroll_move::{
    MessageWheel, MoveError, Mover, Plan, Routes, Wheel, choose, probe,
};
use snip_capture::scroll_report::{ReportError, ScrollOwner, ScrollReader, ScrollReport};
use snip_geometry::{Bitmap, Monitor, Point, Rect, Size};
use snip_stitch::{Step, Stitcher};
use tracing::{info, warn};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::scroll_flow::{Command, End, Input, Phase, Policy, ScrollFlow, Seen, Why};

/// The one-line messages of a scrolling capture.
pub(crate) const NOT_OFFERED: &str = "This part can\u{2019}t be captured by scrolling";
pub(crate) const NEAR_LIMIT: &str = "Almost at the maximum height";
pub(crate) const AT_LIMIT: &str = "Reached the maximum height";
pub(crate) const LOST: &str = "Couldn\u{2019}t line up the next part. Kept the part before it";
pub(crate) const CHANGED: &str = "The page changed while scrolling. Kept the part before it";
pub(crate) const STUCK: &str = "The page stopped moving. Kept the part before it";
pub(crate) const UNSETTLED: &str = "The page kept moving. Kept the part before it";
pub(crate) const HAND_LOST: &str = "Lost the place. Scroll back up a little to carry on";
pub(crate) const ADMIN: &str = "This window runs as administrator. Scroll it yourself";
pub(crate) const NO_ROUTE: &str = "Facet can\u{2019}t scroll this part. Scroll it yourself";
pub(crate) const NOTHING: &str = "Nothing was captured";

/// The smallest part worth scrolling, a side in physical pixels.
const MIN_SIDE: u32 = 64;
/// From this share of the maximum height on, the user is told once.
const NEAR_LIMIT_SHARE: f64 = 0.9;
/// Reads retried in a row before the part counts as gone.
const READ_TRIES: u8 = 3;
/// How wide a scroll bar is at 100% (`SM_CXVSCROLL`), left out of the frames.
const SCROLL_BAR_DIP: f32 = 17.0;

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
}

/// Time, and waiting for the bar.
pub(crate) trait Clock {
    /// Now.
    fn now(&self) -> Instant;
    /// Waits up to `d` for something from the bar.
    fn wait(&mut self, d: Duration, controls: &Receiver<Control>) -> Option<Control>;
    /// Lets `d` pass, whatever the bar says meanwhile.
    fn pause(&mut self, d: Duration);
}

/// What the bar and the input watch tell a running session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    /// The bar's Auto button.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "sent by the bar, which is not built yet")
    )]
    ToggleAuto,
    /// Done or Enter: keep what there is.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "sent by the bar, which is not built yet")
    )]
    Done,
    /// Esc or the cross: throw it away.
    Cancel,
    /// The user's own wheel, keys or scroll bar.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "sent by the input watch, which is not built yet")
    )]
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
        End::Early(Why::Stuck) => Some(STUCK),
        End::Early(Why::Unsettled) => Some(UNSETTLED),
    }
}

/// One capture between two reports.
struct Sample {
    report: ScrollReport,
    frame: Vec<u8>,
    position: f64,
    extent: f64,
}

/// The media boxes of `report` inside `crop`, relative to it: `(left, top, right, bottom)`.
fn media_boxes(report: &ScrollReport, crop: Rect) -> Vec<(usize, usize, usize, usize)> {
    report
        .parts
        .iter()
        .filter(|p| p.media)
        .filter_map(|p| p.rect.intersect(&crop))
        .map(|r| {
            (
                (r.left - crop.left) as usize,
                (r.top - crop.top) as usize,
                (r.right - crop.left) as usize,
                (r.bottom - crop.top) as usize,
            )
        })
        .collect()
}

/// Two frames show the same thing outside `boxes` (images and videos, which may change).
fn same_content(a: &[u8], b: &[u8], width: usize, boxes: &[(usize, usize, usize, usize)]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if boxes.is_empty() {
        return a == b;
    }
    let stride = width * 4;
    for (y, (ra, rb)) in a
        .chunks_exact(stride)
        .zip(b.chunks_exact(stride))
        .enumerate()
    {
        if ra == rb {
            continue;
        }
        let mut spans: Vec<(usize, usize)> = boxes
            .iter()
            .filter(|m| (m.1..m.3).contains(&y))
            .map(|m| (m.0 * 4, (m.2 * 4).min(stride)))
            .collect();
        spans.sort_unstable();
        let mut from = 0;
        for (left, right) in spans.into_iter().chain(Some((stride, stride))) {
            if from < left && ra[from..left] != rb[from..left] {
                return false;
            }
            from = from.max(right);
        }
    }
    true
}

/// The rows as one picture. Each row is freed as soon as it is copied, so the rows and the
/// picture are never both held whole.
fn picture(rows: Vec<Box<[u8]>>, width: u32) -> Option<Bitmap> {
    let height = u32::try_from(rows.len()).ok().filter(|h| *h > 0)?;
    let mut bgra = Vec::new();
    bgra.try_reserve_exact(rows.len() * width as usize * 4)
        .ok()?;
    for row in rows {
        bgra.extend_from_slice(&row);
    }
    Some(Bitmap {
        size: Size {
            w: width,
            h: height,
        },
        bgra,
    })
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
    let Some(mut stitcher) =
        Stitcher::new(width as usize, height as usize, options.max_height as usize)
    else {
        return none(End::Early(Why::Changed), Some(NOT_OFFERED));
    };
    let mut flow = ScrollFlow::new(Policy::new(height), options.auto, clock.now());
    let mut mover: Option<Mover> = None;
    let mut last: Option<Sample> = None;
    // The first settled frame: the picture of a page that never moved.
    let mut first: Option<Vec<u8>> = None;
    let mut joined = 0u32;
    let mut told_near = false;
    let mut told_lost = false;
    let mut shown = (0u32, Mode::Auto);
    let mut input = Input::Tick;
    let end = loop {
        let mut command = flow.on(clock.now(), input);
        // The bar comes first, except before a push: the flow waits for that answer.
        if !matches!(command, Command::Push | Command::End(_))
            && let Ok(control) = controls.try_recv()
        {
            command = flow.on(clock.now(), control_input(control));
        }
        let mode = match flow.phase() {
            Phase::Auto => Mode::Auto,
            Phase::Hand => Mode::Hand,
            Phase::Lost => Mode::Waiting,
            Phase::Ended(_) => shown.1,
        };
        if (joined, mode) != shown {
            shown = (joined, mode);
            emit(ScrollEvent::Progress {
                height: joined,
                mode,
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
                Some(control) => control_input(control),
                None => Input::Tick,
            },
            Command::Capture => {
                let Some(sample) = capture(page) else {
                    break End::Early(Why::Changed);
                };
                let boxes = media_boxes(&sample.0.report, crop);
                let still = last.as_ref().is_some_and(|l| {
                    same_content(&l.frame, &sample.0.frame, width as usize, &boxes)
                });
                let seen = Seen {
                    position: sample.0.position,
                    extent: sample.0.extent,
                    stable: sample.1,
                    still,
                };
                last = Some(sample.0);
                Input::Seen(seen)
            }
            Command::Push => {
                let Some(sample) = last.as_ref() else {
                    break End::Early(Why::Changed);
                };
                if let Some(m) = mover.as_mut() {
                    m.landed(sample.position, sample.extent - sample.position < 0.5);
                }
                let step = match sample.report.guide(crop) {
                    Some(guide) => stitcher.push(&sample.frame, Some(guide)),
                    None => Step::Invalid,
                };
                match step {
                    Step::Accepted(offset) => {
                        let reach = u32::try_from(offset)
                            .unwrap_or(u32::MAX)
                            .saturating_add(height);
                        joined = joined.max(reach);
                        if first.is_none() {
                            first = Some(sample.frame.clone());
                        }
                    }
                    Step::Limit => joined = options.max_height,
                    Step::Lost | Step::Invalid => {}
                }
                if !told_near
                    && f64::from(joined) >= f64::from(options.max_height) * NEAR_LIMIT_SHARE
                    && step != Step::Limit
                {
                    told_near = true;
                    emit(ScrollEvent::Say(NEAR_LIMIT));
                }
                Input::Pushed {
                    step,
                    pending: !stitcher.pending_media().is_empty(),
                }
            }
            Command::ScrollTo(target) => {
                let moved = last.as_ref().ok_or(MoveError::NoRoute).and_then(|sample| {
                    if mover.is_none() {
                        mover = choose(page.routes()).map(Mover::new);
                        if let Some(m) = &mover {
                            info!(route = ?m.route(), "scroll: route chosen");
                        }
                    }
                    let m = mover.as_mut().ok_or(MoveError::NoRoute)?;
                    let plan = m.plan(sample.position, target, f64::from(height))?;
                    page.scroll(&sample.report, plan)?;
                    if !m.route().exact() {
                        glide(page, clock, sample.position);
                    }
                    Ok(())
                });
                match moved {
                    Ok(()) => Input::Tick,
                    Err(why) => {
                        // Facet can't move this part: the user can, and the run goes on.
                        info!(?why, "scroll: no automatic move; by hand from here");
                        emit(ScrollEvent::Say(if why == MoveError::Denied {
                            ADMIN
                        } else {
                            NO_ROUTE
                        }));
                        Input::UserScrolled
                    }
                }
            }
        };
    };
    if !end.keeps() {
        return none(end, None);
    }
    let rows = stitcher.finish();
    let picture = if rows.is_empty() {
        // Nothing was joined: the first settled frame alone is still a true picture.
        first.map(|bgra| Bitmap {
            size: Size {
                w: width,
                h: height,
            },
            bgra,
        })
    } else {
        picture(rows, width)
    };
    Outcome {
        end,
        says: if picture.is_none() {
            Some(NOTHING)
        } else {
            says(end)
        },
        picture,
    }
}

fn control_input(control: Control) -> Input {
    match control {
        Control::ToggleAuto => Input::ToggleAuto,
        Control::Done => Input::Done,
        Control::Cancel => Input::Cancel,
        Control::UserScrolled => Input::UserScrolled,
    }
}

/// A frame between two reads, and whether the two reads agree. `None` when the part is
/// gone, stopped scrolling or gives no picture.
fn capture(page: &mut dyn Page) -> Option<(Sample, bool)> {
    let before = read(page)?;
    let frame = page.frame()?;
    let after = read(page)?;
    let (position, extent) = (before.position()?, before.extent()?);
    let stable = before.same_as(&after);
    Some((
        Sample {
            report: before,
            frame,
            position,
            extent,
        },
        stable,
    ))
}

/// How often the position is read while a wheel step glides.
const GLIDE_GAP: Duration = Duration::from_millis(20);
/// A wheel step has come to rest when the position stood this long.
const GLIDE_REST: Duration = Duration::from_millis(60);
/// The longest a wheel step is watched.
const GLIDE_MAX: Duration = Duration::from_millis(1500);

/// Waits out a wheel step's glide: apps animate a wheel turn, and the flow takes a
/// position that keeps changing after its own move for the user's hand. Returns once the
/// position has left `from` and then stood for [`GLIDE_REST`], or after [`GLIDE_MAX`].
fn glide(page: &mut dyn Page, clock: &mut dyn Clock, from: f64) {
    let start = clock.now();
    let mut at = from;
    let mut since = start;
    while clock.now().duration_since(start) < GLIDE_MAX {
        clock.pause(GLIDE_GAP);
        let Some(now_at) = page.read().ok().and_then(|r| r.position()) else {
            return;
        };
        if (now_at - at).abs() >= 0.5 {
            at = now_at;
            since = clock.now();
        } else if (at - from).abs() >= 0.5 && clock.now().duration_since(since) >= GLIDE_REST {
            return;
        }
    }
}

/// One report; a read that timed out is tried again.
fn read(page: &mut dyn Page) -> Option<ScrollReport> {
    for _ in 0..READ_TRIES {
        match page.read() {
            Ok(report) => return Some(report),
            Err(ReportError::TimedOut | ReportError::Unavailable) => {}
            Err(ReportError::Gone | ReportError::NotScrollable) => return None,
        }
    }
    None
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

    fn pause(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The picked part on the real screen.
struct LivePage {
    reader: ScrollReader,
    owner: ScrollOwner,
    frames: MonitorFrames,
    wheel: Option<MessageWheel>,
    percent: Receiver<Duration>,
    percent_took: Option<Duration>,
}

impl Page for LivePage {
    fn read(&mut self) -> Result<ScrollReport, ReportError> {
        self.reader.read(
            &self.owner,
            Instant::now() + snip_capture::scroll_report::READ_DEADLINE,
        )
    }

    fn frame(&mut self) -> Option<Vec<u8>> {
        match self.frames.frame() {
            Ok(bitmap) => Some(bitmap.bgra),
            Err(e) => {
                warn!("scroll: no frame: {e}");
                None
            }
        }
    }

    fn crop(&self) -> Rect {
        self.frames.crop()
    }

    fn routes(&mut self) -> Routes {
        if self.percent_took.is_none() {
            self.percent_took = self.percent.try_recv().ok();
        }
        Routes {
            percent_probe: self.percent_took,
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
            Plan::Wheel(notches) => self.wheel.as_mut().ok_or(MoveError::NoRoute)?.send(notches),
        }
    }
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
    /// Tells the run what the bar or the input watch saw.
    pub(crate) fn tell(&self, control: Control) {
        let _ = self.controls.send(control);
    }
}

/// What [`start`] needs: the picked zone, the monitor it lies on and the renderer's device.
pub(crate) struct Pick {
    /// The zone the user picked, physical pixels on the virtual desktop.
    pub zone: Rect,
    /// The monitor that holds it.
    pub monitor: Monitor,
    /// A hardware device whose context is protected for use from more than one thread.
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
            let outcome = live(pick, options, &rx, &sink);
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
    let refused = Outcome {
        end: End::Early(Why::Changed),
        picture: None,
        says: Some(NOT_OFFERED),
    };
    let zone = pick.zone;
    let point = Point {
        x: zone.left + (zone.width() / 2) as i32,
        y: zone.top + (zone.height() / 2) as i32,
    };
    let Ok(reader) = ScrollReader::new() else {
        return refused;
    };
    let Some(owner) = reader.owner_at(point) else {
        info!("scroll: nothing under the pick reports its scroll position");
        return refused;
    };
    let Ok(first) = reader.read(
        &owner,
        Instant::now() + snip_capture::scroll_report::READ_DEADLINE,
    ) else {
        return refused;
    };
    let Some(crop) = first
        .extent()
        .and_then(|_| crop_for(first.rect, zone, pick.monitor.scale_percent))
    else {
        return refused;
    };
    let Some(frames) = MonitorFrames::new(pick.device, pick.monitor, crop) else {
        return refused;
    };
    // Before any window of Facet's own goes over the part.
    let wheel = MessageWheel::at(point, owner.pid);
    let mut page = LivePage {
        reader,
        owner,
        frames,
        wheel,
        percent: probe(point),
        percent_took: None,
    };
    info!(
        width = crop.width(),
        height = crop.height(),
        wheel_window = page.wheel.is_some(),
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

#[cfg(test)]
mod tests;
