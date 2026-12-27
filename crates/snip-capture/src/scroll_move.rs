//! Moving the scrolled part for the scrolling capture, three ways behind one interface.
//!
//! 1. [`Route::WheelMessage`]: `WM_MOUSEWHEEL` posted to the part's own window. No real
//!    input: the pointer is neither read nor moved and the focus stays where it is. The
//!    distance of one notch belongs to the app and the user's wheel setting, so the first
//!    steps send one notch and later steps are sized from what two of them moved. The
//!    first choice wherever the picked window takes such messages.
//! 2. [`Route::Percent`]: UI Automation's `SetScrollPercent`. Exact, no input, no pointer,
//!    but only for parts that nothing else moves, and only when it is fast. UI Automation
//!    can wait two seconds inside the call before it reaches the provider (seen with Edge
//!    and with a WPF scroll viewer on a desktop that is not shown, r1222), and any call
//!    through the Scroll pattern brings the part's window to the front. So the route is
//!    timed first, on a thread of its own ([`timed_scroll`]: `Scroll` by "no amount", which
//!    waits the same two seconds), and taken only when that call returned at once.
//!    That timing call is not harmless either, which is why it is not made where wheel
//!    messages work: Chromium answers "no amount" by putting the page where its
//!    accessibility data last knew it, so a move under way is cut short or goes back a
//!    little (the third look, r1222). And `SetScrollPercent(-1, -1)` is taken as "to the
//!    top" (seen with Edge 159). A call under way cannot be called back: when the run ends
//!    or the user takes the page within its two seconds, it still arrives.
//! 3. [`Route::WheelInput`]: real wheel input, for parts that take neither. Off unless the
//!    caller allows it, and only while the pointer rests inside the part: Facet never moves
//!    the pointer.
//!
//! [`Mover`] holds the choice and the step sizes and is pure; the Windows calls sit behind
//! [`Wheel`] so tests drive it with a fake.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect};

use crate::scroll_areas::{ScrollArea, is_there, window_in};
use crate::scroll_report::{MeasuredPosition, READ_DEADLINE, ScrollReader};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    VK_CONTROL, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GA_PARENT, GA_ROOT, GA_ROOTOWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW,
    GetCursorPos, GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, PostMessageW, WDA_EXCLUDEFROMCAPTURE, WM_MOUSEWHEEL, WS_EX_TRANSPARENT,
};
use windows::core::PCWSTR;

/// One wheel notch (`WHEEL_DELTA`).
const NOTCH: i32 = 120;
/// The timing call must return within this for the percent route.
pub const PERCENT_FAST: Duration = Duration::from_millis(150);
/// The most top-level windows looked at above the part's, so a changing window order can
/// never keep the walk going.
const MAX_WINDOWS: usize = 2000;
/// The most notches one step sends.
const MAX_NOTCHES: i32 = 40;
/// How far an auto-hidden taskbar may reach into the part and still be no cover, in
/// physical pixels (it keeps two pixels at 100%).
const SLIVER: u32 = 6;
/// Two steps agree on a notch when they differ by no more than this, in physical pixels
/// (a provider rounds its position).
const NOTCH_AGREES: f64 = 2.0;
/// How long a part must have rested that stands short of where the last wheel step should
/// have brought it, before that is taken for where it stays.
const STALLED: Duration = Duration::from_millis(1500);
/// The same while the size of a notch is not known, for a step of less than a tenth of the
/// view: a wheel seldom moves so little, the start of a step always does.
const BARELY_MOVED: Duration = Duration::from_secs(1);
/// After this many steps that did stay short, the page has its own idea of where to stop
/// (it snaps to its sections), and none is waited for any more.
const SHORT_STEPS: u8 = 2;

/// When the first automatic turn and its confirmation moved nothing.
pub const NO_MEASURED_MOVE: &str = "Facet can’t scroll this part, or it is already at the end";

/// What a position measured after a successful automatic wheel post proves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnResult {
    /// No outstanding turn, or its result is not yet clear.
    Wait,
    /// A fresh measurement shows motion since the post.
    Moved,
    /// Try a second turn after giving a slow page time to add rows.
    Retry,
    /// No turn ever moved the content. Discard the first view and say [`NO_MEASURED_MOVE`].
    Refused,
    /// Two attempts at the same place after earlier progress.
    End,
}

/// For areas with no range, never infer an end from idle time by itself.
/// Use a fresh instance when entering automatic mode.
#[derive(Default)]
pub struct MeasuredTurns {
    pending: Option<(Instant, i64)>,
    retry: Option<i64>,
    moved: bool,
}

impl MeasuredTurns {
    /// Call only after a turn went out, with the position it started from.
    pub fn posted(&mut self, at: Instant, from: i64) {
        self.pending = Some((at, from));
        if self.retry != Some(from) {
            self.retry = None;
        }
    }

    /// Call on fresh samples, with the same clock as `posted`. A torn or late
    /// report cannot confirm stillness. The session owns the no-answer timeout.
    pub fn observe(&mut self, sample: MeasuredPosition) -> TurnResult {
        let Some((started, from)) = self.pending else {
            return TurnResult::Wait;
        };
        if sample.at - sample.took / 2 < started {
            return TurnResult::Wait;
        }
        let Some(position) = sample.position.filter(|_| sample.agreeing > 0) else {
            self.pending = Some((sample.at, from));
            return TurnResult::Wait;
        };
        if position != from {
            self.pending = None;
            self.retry = None;
            self.moved = true;
            return TurnResult::Moved;
        }
        if sample.at.duration_since(started) < STALLED {
            return TurnResult::Wait;
        }
        self.pending = None;
        if self.retry.take() != Some(from) {
            self.retry = Some(from);
            TurnResult::Retry
        } else if self.moved {
            TurnResult::End
        } else {
            TurnResult::Refused
        }
    }
}

/// How the part is moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// `SetScrollPercent`: lands on the asked position.
    Percent,
    /// Wheel messages posted to the part's window: lands near it.
    WheelMessage,
    /// Real wheel input: lands near it.
    WheelInput,
}

impl Route {
    /// The route lands on the asked position to the pixel.
    pub fn exact(self) -> bool {
        self == Route::Percent
    }
}

/// Why a move was not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveError {
    /// Windows refused the message: the window runs with more rights (as administrator).
    Denied,
    /// The window is gone.
    Gone,
    /// One notch moves the part further than a step may go.
    StepTooLarge,
    /// The pointer is not inside the part (real wheel input goes to what is under it).
    PointerOutside,
    /// No route moves this part.
    NoRoute,
    /// Another window lies over every place of the picked window a wheel message could be
    /// aimed at: nothing is sent, as nothing is looked at while the part is covered.
    Covered,
    /// Ctrl or Shift is held down: a wheel turn would zoom the page or move it sideways.
    /// Nothing is sent until the key is up ([`wheel_key_held`]).
    KeyHeld,
}

/// What the session does for one move.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Plan {
    /// Call `SetScrollPercent` with the percent of this physical position.
    Percent(f64),
    /// Send this many notches: above zero scrolls down.
    Wheel(i32),
}

/// What is known of the percent route in this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Percent {
    /// Not timed and not to be used: wheel messages move this part, and the timing call
    /// would disturb it.
    NotTimed,
    /// The timing call ([`timed_scroll`]) has not returned.
    Trying,
    /// How long the timing call took.
    Took(Duration),
}

/// What the routes may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Routes {
    /// The percent route, as far as this run knows it.
    pub percent: Percent,
    /// The part's window takes posted wheel messages.
    pub wheel_message: bool,
    /// Real wheel input is allowed.
    pub wheel_input: bool,
}

/// The first way that can be used: wheel messages where the part's window takes them; else
/// the exact route, when its timing call returned within [`PERCENT_FAST`] (while that call
/// has not returned it counts as slow); else real wheel input, where allowed.
pub fn choose(routes: Routes) -> Option<Route> {
    if routes.wheel_message {
        return Some(Route::WheelMessage);
    }
    match routes.percent {
        Percent::Took(d) if d <= PERCENT_FAST => Some(Route::Percent),
        Percent::NotTimed | Percent::Trying | Percent::Took(_) => {
            routes.wheel_input.then_some(Route::WheelInput)
        }
    }
}

/// Whether the exact route is timed at all for a part with this many places a wheel
/// message can be aimed at: only where there is none. The timing call itself disturbs a
/// page (a move under way is cut short) and brings its window to the front.
pub fn times_the_exact_route(wheel_places: usize) -> bool {
    wheel_places == 0
}

/// The route in use and, for the wheel routes, what one notch moves.
#[derive(Debug, Clone)]
pub struct Mover {
    route: Route,
    /// Physical pixels one notch moves, once two steps have agreed on it.
    per_notch: Option<f64>,
    /// What one step measured, until a second one agrees.
    measured: Option<f64>,
    /// The step still to be measured: notches sent and the position they left from.
    sent: Option<(i32, f64)>,
    /// Steps that stayed short of where they should have ended, however long they had.
    short: u8,
}

impl Mover {
    /// A mover on `route`.
    pub fn new(route: Route) -> Mover {
        Mover {
            route,
            per_notch: None,
            measured: None,
            sent: None,
            short: 0,
        }
    }

    /// The route in use.
    pub fn route(&self) -> Route {
        self.route
    }

    /// Physical pixels one notch moves, once known: two steps in a row that moved the same
    /// distance a notch. It stays for the run. One step alone proves nothing: a page whose
    /// animation stalls half-way looks settled there, and what it had moved by then would
    /// be taken for a notch (seen on a loaded PC: 33 px instead of 267, and the next step
    /// sent eight notches).
    pub fn per_notch(&self) -> Option<f64> {
        self.per_notch
    }

    /// The move from `from` towards `target` (physical pixels from the top of the content).
    /// A wheel step never goes past `target` on the way down, so the next frame overlaps
    /// the last one at least as much as the caller planned; `most` is the furthest one step
    /// may go at all (the frame height the stitcher can still join).
    pub fn plan(&mut self, from: f64, target: f64, most: f64) -> Result<Plan, MoveError> {
        if self.route == Route::Percent {
            return Ok(Plan::Percent(target));
        }
        let distance = target - from;
        if distance.abs() < 0.5 {
            return Ok(Plan::Wheel(0));
        }
        let notches = match self.per_notch {
            // Unknown yet: one notch shows what it moves.
            None => 1,
            Some(px) if px > most => return Err(MoveError::StepTooLarge),
            // Down: as many whole notches as fit, at least one. Up (a step back): enough
            // to pass the target, so the frame lands on rows already joined.
            Some(px) if distance > 0.0 => ((distance / px).floor() as i32).max(1),
            // Two notches of 266.99 px are not three because the last digits differ.
            Some(px) => ((-distance / px - 0.01).ceil() as i32).max(1),
        }
        .min(MAX_NOTCHES);
        let signed = if distance > 0.0 { notches } else { -notches };
        self.sent = Some((signed, from));
        Ok(Plan::Wheel(signed))
    }

    /// How long the part, now at `position`, must have rested before what it shows may be
    /// joined; zero when nothing speaks against the usual moment.
    ///
    /// On a busy PC a wheel step can stall part of the way: the report stands a few pixels
    /// into the step, the window may show the page further on, and both hold still for
    /// longer than a settled page needs. A frame taken then belongs to no reported place.
    /// So a part that stands short of where the step should end is looked at for longer.
    /// `at_end`: the top or bottom of the content, where a step is cut short. `view`: the
    /// height of the part.
    pub fn rest(&self, position: f64, at_end: bool, view: f64) -> Duration {
        let Some((notches, from)) = self.sent else {
            return Duration::ZERO;
        };
        let moved = (position - from) * f64::from(notches.signum());
        if at_end || moved < 0.5 || self.short >= SHORT_STEPS {
            return Duration::ZERO;
        }
        match self.per_notch.or(self.measured) {
            Some(_) if self.stands_short(notches, moved) => STALLED,
            None if moved < view / 10.0 => BARELY_MOVED,
            _ => Duration::ZERO,
        }
    }

    /// Whether `moved` is less than what `notches` move, as far as that is known.
    fn stands_short(&self, notches: i32, moved: f64) -> bool {
        let count = f64::from(notches.abs());
        self.per_notch
            .or(self.measured)
            .is_some_and(|px| moved + NOTCH_AGREES + count < px * count)
    }

    /// Tells where the part settled after the last wheel step; `at_end` when that is the
    /// top or bottom of the content, where a step is cut short and says nothing.
    pub fn landed(&mut self, position: f64, at_end: bool) {
        let Some((notches, from)) = self.sent.take() else {
            return;
        };
        let moved = (position - from).abs();
        if at_end || notches == 0 || moved < 0.5 {
            return;
        }
        if self.stands_short(notches, moved) {
            self.short = self.short.saturating_add(1);
        }
        if self.per_notch.is_some() {
            return;
        }
        let now = moved / f64::from(notches.abs());
        match self.measured {
            Some(before) if (before - now).abs() <= NOTCH_AGREES => {
                self.per_notch = Some(before.max(now));
            }
            _ => self.measured = Some(now),
        }
    }
}

/// Whether Ctrl or Shift is held down now, with or without the focus. A wheel message says
/// which keys are down, but a browser asks the keyboard as well: with Ctrl held for
/// something else, a notch of Facet's zooms the page, and with Shift it moves it sideways.
fn wheel_key_held() -> bool {
    [VK_CONTROL, VK_SHIFT]
        .iter()
        // SAFETY: a plain query.
        .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } < 0)
}

/// Sends wheel notches to the part.
pub trait Wheel {
    /// `notches` above zero scrolls down, below zero up.
    fn send(&mut self, notches: i32) -> Result<(), MoveError>;
}

/// [`Route::WheelMessage`]: `WM_MOUSEWHEEL` posted to the picked window at one place of
/// it, which is where Windows sends a real wheel turn with the pointer there.
///
/// A message only ever goes to the picked top-level window, and only while that window is
/// what shows at the place: both are checked before every message. Another window of the
/// same program over the place (a second browser window) is not the picked one, and a
/// turn there would scroll a page the user did not pick.
#[derive(Debug, Clone, Copy)]
pub struct MessageWheel {
    hwnd: isize,
    /// The picked top-level window, which `hwnd` is or lies in.
    window: PartWindow,
    /// The process the window belonged to when it was found.
    pid: u32,
    point: Point,
}

impl MessageWheel {
    /// The window of process `pid` at `point` (physical screen pixels) in the picked
    /// top-level window `window`, whatever lies in front of that now. `None` when another
    /// process's window is there.
    pub fn at(point: Point, pid: u32, window: PartWindow) -> Option<MessageWheel> {
        let hwnd = taker(window_in(HWND(window.root as *mut _), point));
        let mut owner = 0u32;
        // SAFETY: a plain query; for a handle that is no window it leaves `owner` at 0.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut owner)) };
        (owner == pid).then_some(MessageWheel {
            hwnd: hwnd.0 as isize,
            window,
            pid,
            point,
        })
    }

    /// Where the turns go, physical screen pixels.
    pub fn point(&self) -> Point {
        self.point
    }
}

/// The window a wheel message for `hwnd` is posted to: `hwnd` itself, but for the child
/// window Chromium keeps over a page (`Chrome_RenderWidgetHostHWND`) its parent. That child
/// hands the turn to its parent's own handler and leaves the message unhandled, and Windows
/// then passes an unhandled turn on to the parent as well: one notch counted twice (seen
/// with Edge 159 on a hidden desktop, r1222: 533 px instead of 267 at 200%).
fn taker(hwnd: HWND) -> HWND {
    let mut class = [0u16; 64];
    // SAFETY: plain window queries; a window that closes in between makes them fail.
    unsafe {
        let n = GetClassNameW(hwnd, &mut class).clamp(0, 64) as usize;
        if String::from_utf16_lossy(&class[..n]) != "Chrome_RenderWidgetHostHWND" {
            return hwnd;
        }
        GetAncestor(hwnd, GA_PARENT)
    }
}

/// `WM_MOUSEWHEEL`'s parameters for `notches` at `point`: the turn in the high word of
/// `wParam` (a positive value turns away from the user, which scrolls up), no keys in its
/// low word, and the pointer's screen position in `lParam`.
fn wheel_params(notches: i32, point: Point) -> (usize, isize) {
    let delta = (-notches * NOTCH) as i16;
    let wparam = ((delta as u16 as u32) << 16) as usize;
    let lparam = (((point.y as u16 as u32) << 16) | (point.x as u16 as u32)) as isize;
    (wparam, lparam)
}

impl Wheel for MessageWheel {
    fn send(&mut self, notches: i32) -> Result<(), MoveError> {
        if notches == 0 {
            return Ok(());
        }
        // The window may have closed and its handle gone to another program's window since
        // it was found: nothing is posted to a window that is not the part's process's.
        let mut owner = 0u32;
        // SAFETY: a plain query; for a handle that is no window it leaves `owner` at 0.
        unsafe { GetWindowThreadProcessId(HWND(self.hwnd as *mut _), Some(&raw mut owner)) };
        // SAFETY: a plain query; a handle that is no window has no ancestor.
        let root = unsafe { GetAncestor(HWND(self.hwnd as *mut _), GA_ROOT) };
        if owner != self.pid || root.0 as isize != self.window.root {
            return Err(MoveError::Gone);
        }
        // Something else shows at the place now: a turn there would be its turn.
        if !self.window.shows_at(self.point) {
            return Err(MoveError::Covered);
        }
        if wheel_key_held() {
            return Err(MoveError::KeyHeld);
        }
        // A message holds at most 273 notches (a 16-bit turn); the mover sends far fewer.
        let (wparam, lparam) = wheel_params(notches, self.point);
        // SAFETY: posting to a window handle is safe even when the window is gone.
        let posted = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_MOUSEWHEEL,
                WPARAM(wparam),
                LPARAM(lparam),
            )
        };
        match posted {
            Ok(()) => Ok(()),
            // A window with more rights than Facet takes no messages from it.
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => Err(MoveError::Denied),
            Err(_) => Err(MoveError::Gone),
        }
    }
}

/// [`Route::WheelInput`]: a real wheel turn. Windows gives it to the window under the
/// pointer, so it is sent only while the pointer rests inside `part`; the pointer is never
/// moved.
#[derive(Debug, Clone, Copy)]
pub struct InputWheel {
    /// The part's rectangle on screen, physical pixels.
    pub part: Rect,
}

impl Wheel for InputWheel {
    fn send(&mut self, notches: i32) -> Result<(), MoveError> {
        if notches == 0 {
            return Ok(());
        }
        let mut at = POINT::default();
        // SAFETY: writes the pointer's position into a live local.
        if unsafe { GetCursorPos(&raw mut at) }.is_err()
            || !self.part.contains(Point { x: at.x, y: at.y })
        {
            return Err(MoveError::PointerOutside);
        }
        if wheel_key_held() {
            return Err(MoveError::KeyHeld);
        }
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    // A positive turn scrolls up, as in the message.
                    mouseData: (-notches * NOTCH) as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    ..Default::default()
                },
            },
        };
        // SAFETY: one fully initialised input record of the size given.
        let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
        if sent == 1 {
            Ok(())
        } else {
            // Another thread blocks input. (Input refused because the window under the
            // pointer has more rights is not reported at all: the page then simply does
            // not move, and the run stops as stuck.)
            Err(MoveError::Denied)
        }
    }
}

/// Times a request to scroll on `area`, on a thread of its own, and tells how long the call
/// took when it returns, which can be two seconds later. The request scrolls by "no amount"
/// ([`ScrollReader::scroll_nothing`]): a page at rest stays where it is, but the call is no
/// secret to it (see the module's notes), so it is made only for a part that nothing else
/// moves ([`times_the_exact_route`]), where no move of Facet's can be under way when it
/// arrives. It cannot be called back.
///
/// The thread finds the area again by its window and identity, so a window of Facet's that
/// comes over it meanwhile (the run's shield) makes no difference. Nothing arrives when the
/// area is gone or the call fails: the percent route is then not taken.
pub fn timed_scroll(area: ScrollArea) -> Receiver<Duration> {
    let (tx, rx) = channel();
    if area.needs_measurement() {
        return rx;
    }
    // Without a thread there is no answer, and the percent route is not taken.
    let _ = std::thread::Builder::new()
        .name("snip-scroll-timing".into())
        .spawn(move || {
            // SAFETY: COM for this new thread, left again below when it was entered.
            let entered = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            if let Some(took) = time_scroll(&area) {
                let _ = tx.send(took);
            }
            if entered {
                // SAFETY: pairs with the successful CoInitializeEx above; every COM object
                // of this thread was dropped inside `time_scroll`.
                unsafe { CoUninitialize() };
            }
        });
    rx
}

/// How long a request to scroll by nothing takes on `area`.
fn time_scroll(area: &ScrollArea) -> Option<Duration> {
    let reader = ScrollReader::new().ok()?;
    let owner = reader.owner(area).ok()?;
    // The report builds what the provider needs; without it the first call measures that.
    reader.read(&owner, Instant::now() + READ_DEADLINE).ok()?;
    let start = Instant::now();
    reader.scroll_nothing(&owner).ok()?;
    Some(start.elapsed())
}

/// The top-level window that shows the picked part, to see whether another window lies
/// over it ([`PartWindow::covered`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartWindow {
    root: isize,
}

impl PartWindow {
    /// The top-level window `window`. `None` when it is gone or minimised.
    pub fn of(window: isize) -> Option<PartWindow> {
        is_there(window).then_some(PartWindow { root: window })
    }

    /// Whether the picked window itself is what shows at `point`: nothing that would be in
    /// a frame lies over it there.
    pub fn shows_at(&self, point: Point) -> bool {
        !self.covered(Rect {
            left: point.x,
            top: point.y,
            right: point.x + 1,
            bottom: point.y + 1,
        })
    }

    /// Whether another window lies over `crop` (physical screen pixels) in front of the
    /// picked window: a notification, a pop-up, a window dragged across, a second window of
    /// the same program, and the picked window's own menus and tooltips too. Each of them
    /// would be in the frames, lies still over a page that moves, and over the last new rows
    /// nothing else would catch it. Left out is only what is in no frame or shows nothing:
    /// this process's own windows and any window that is left out of captures (the bar and
    /// border, a recording's control bar), windows that are not shown (hidden, minimised,
    /// cloaked), other programs' windows the pointer goes through (`WS_EX_TRANSPARENT`:
    /// overlays that cover the whole screen while showing nothing), and the sliver an
    /// auto-hidden taskbar keeps at the screen's edge. A window the pointer goes through
    /// that the picked window owns does count: a browser's address bubble and its tooltips
    /// are such windows, and they show.
    pub fn covered(&self, crop: Rect) -> bool {
        let own = std::process::id();
        let mut after = HWND::default();
        for _ in 0..MAX_WINDOWS {
            // SAFETY: a plain query; with no parent it walks the top-level windows from
            // the front, each call from the window the last one gave.
            let Ok(hwnd) =
                (unsafe { FindWindowExW(None, Some(after), PCWSTR::null(), PCWSTR::null()) })
            else {
                return false;
            };
            if hwnd.is_invalid() || hwnd.0 as isize == self.root {
                // The end of the list, or the part's own window: nothing lay in front.
                return false;
            }
            after = hwnd;
            if covers(hwnd, crop, own, self.root) {
                return true;
            }
        }
        false
    }
}

/// Whether `hwnd`, a top-level window in front of the picked one (`root`), would show in a
/// frame of `crop`.
fn covers(hwnd: HWND, crop: Rect, own: u32, root: isize) -> bool {
    // SAFETY: plain window queries with live out pointers; a window that closes in between
    // makes them fail, which counts as "not there".
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&raw mut pid));
        if pid == own {
            return false;
        }
        // Left out of captures by its own program: it is in no frame.
        let mut affinity = 0u32;
        if GetWindowDisplayAffinity(hwnd, &raw mut affinity).is_ok()
            && affinity == WDA_EXCLUDEFROMCAPTURE.0
        {
            return false;
        }
        // A window the pointer goes through shows nothing as a rule, unless it is the
        // picked window's own (its address bubble, a tooltip).
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0
            && GetAncestor(hwnd, GA_ROOTOWNER).0 as isize != root
        {
            return false;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return false;
        }
        // What shows of the window, without the unseen border it is resized by.
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            return false;
        }
        let window = Rect {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        };
        if !overlaps(window, crop) {
            return false;
        }
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class).clamp(0, 64) as usize;
        !taskbar_sliver(&String::from_utf16_lossy(&class[..n]), window, crop)
    }
}

/// Two rectangles share at least one pixel.
fn overlaps(a: Rect, b: Rect) -> bool {
    a.intersect(&b).is_some_and(|both| !both.is_empty())
}

/// The few pixels an auto-hidden taskbar keeps on screen: a window of the taskbar's class
/// that reaches into `crop` by no more than [`SLIVER`] in one direction. A taskbar that
/// shows (or slides in) reaches further and is a cover like any other window.
fn taskbar_sliver(class: &str, window: Rect, crop: Rect) -> bool {
    matches!(class, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
        && window
            .intersect(&crop)
            .is_some_and(|both| both.width().min(both.height()) <= SLIVER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_or_uncertain_samples_never_confirm_an_end() {
        let start = Instant::now();
        let still = |ms| MeasuredPosition {
            at: start + Duration::from_millis(ms),
            position: Some(0),
            took: Duration::from_millis(20),
            agreeing: 40,
            matched: 40,
        };
        let mut turns = MeasuredTurns::default();
        turns.posted(start, 0);
        let stale = MeasuredPosition {
            position: Some(10),
            ..still(5)
        };
        assert_eq!(turns.observe(stale), TurnResult::Wait);
        let torn = MeasuredPosition {
            position: None,
            ..still(1600)
        };
        assert_eq!(turns.observe(torn), TurnResult::Wait);
        assert_eq!(turns.observe(still(1700)), TurnResult::Wait);
        assert_eq!(turns.observe(still(3200)), TurnResult::Retry);
        assert_eq!(turns.observe(still(5200)), TurnResult::Wait);
        turns.posted(start + Duration::from_millis(5300), 0);
        let loaded = MeasuredPosition {
            position: Some(40),
            ..still(5800)
        };
        assert_eq!(turns.observe(loaded), TurnResult::Moved);
    }

    fn routes(percent: Percent, message: bool, input: bool) -> Routes {
        Routes {
            percent,
            wheel_message: message,
            wheel_input: input,
        }
    }

    fn took(ms: u64) -> Percent {
        Percent::Took(Duration::from_millis(ms))
    }

    /// Wheel messages come first wherever the part's window takes them, and the exact
    /// route is then neither timed nor used: its timing call cuts a move under way short
    /// and brings the window to the front (the third look's T1). Without them the exact
    /// route is taken only when its timing call came back fast.
    #[test]
    fn wheel_messages_come_first_and_the_exact_route_only_where_nothing_else_moves() {
        for percent in [Percent::NotTimed, Percent::Trying, took(3), took(2010)] {
            assert_eq!(
                choose(routes(percent, true, true)),
                Some(Route::WheelMessage)
            );
        }
        assert!(!times_the_exact_route(2) && !times_the_exact_route(1));
        assert!(times_the_exact_route(0));
        assert_eq!(choose(routes(took(3), false, true)), Some(Route::Percent));
        // Two seconds inside UI Automation, or no answer yet: real input, only when allowed.
        assert_eq!(
            choose(routes(Percent::Trying, false, true)),
            Some(Route::WheelInput)
        );
        assert_eq!(
            choose(routes(took(2010), false, true)),
            Some(Route::WheelInput)
        );
        assert_eq!(choose(routes(took(2010), false, false)), None);
        assert_eq!(choose(routes(Percent::Trying, false, false)), None);
        assert_eq!(choose(routes(Percent::NotTimed, false, false)), None);
    }

    /// An auto-hidden taskbar's sliver at the screen's edge is no cover; a taskbar that
    /// shows is one, and so is any other window however thin.
    #[test]
    fn an_auto_hidden_taskbars_sliver_is_no_cover() {
        let crop = Rect {
            left: 0,
            top: 100,
            right: 1920,
            bottom: 1080,
        };
        let at = |top| Rect {
            left: 0,
            top,
            right: 1920,
            bottom: 1128,
        };
        assert!(taskbar_sliver("Shell_TrayWnd", at(1078), crop));
        assert!(taskbar_sliver("Shell_SecondaryTrayWnd", at(1076), crop));
        assert!(!taskbar_sliver("Shell_TrayWnd", at(1032), crop));
        assert!(!taskbar_sliver("Chrome_WidgetWin_1", at(1078), crop));
    }

    /// A window covers the part when it shares pixels with the crop; touching edges do
    /// not count.
    #[test]
    fn only_a_window_that_shares_pixels_with_the_crop_covers_it() {
        let crop = Rect {
            left: 100,
            top: 100,
            right: 500,
            bottom: 700,
        };
        let at = |left, top, right, bottom| Rect {
            left,
            top,
            right,
            bottom,
        };
        assert!(overlaps(at(400, 600, 800, 900), crop));
        assert!(overlaps(at(0, 0, 2000, 2000), crop));
        assert!(!overlaps(at(500, 100, 900, 700), crop));
        assert!(!overlaps(at(100, 700, 500, 900), crop));
        assert!(!overlaps(at(0, 0, 0, 0), crop));
    }

    #[test]
    fn a_percent_move_asks_for_the_target_itself() {
        let mut m = Mover::new(Route::Percent);
        assert_eq!(m.plan(100.0, 400.0, 900.0), Ok(Plan::Percent(400.0)));
        assert!(m.route().exact());
    }

    /// The first wheel steps send one notch each until two of them moved the same distance;
    /// later steps send as many whole notches as stay at or before the target, and a step
    /// back passes it.
    #[test]
    fn wheel_steps_are_sized_from_what_two_notches_agreed_on() {
        let mut m = Mover::new(Route::WheelMessage);
        assert_eq!(m.plan(0.0, 300.0, 900.0), Ok(Plan::Wheel(1)));
        m.landed(133.0, false);
        // One step proves nothing yet: one notch again.
        assert_eq!(m.per_notch(), None);
        assert_eq!(m.plan(133.0, 433.0, 900.0), Ok(Plan::Wheel(1)));
        m.landed(266.0, false);
        assert_eq!(m.per_notch(), Some(133.0));
        // 300 px wanted: two notches (266 px), never three.
        assert_eq!(m.plan(266.0, 566.0, 900.0), Ok(Plan::Wheel(2)));
        m.landed(532.0, false);
        assert_eq!(m.per_notch(), Some(133.0));
        // Less than one notch wanted: still one, or the run would stand still.
        assert_eq!(m.plan(532.0, 583.0, 900.0), Ok(Plan::Wheel(1)));
        m.landed(665.0, false);
        // Back up to 532: one notch reaches it exactly; to 433: two, passing it.
        assert_eq!(m.plan(665.0, 532.0, 900.0), Ok(Plan::Wheel(-1)));
        m.landed(532.0, false);
        assert_eq!(m.plan(532.0, 333.0, 900.0), Ok(Plan::Wheel(-2)));
    }

    /// A step whose animation stalled looks settled part of the way: what it had moved is
    /// not a notch. Neither a stall before the size is known nor one after it changes what
    /// the next steps send.
    #[test]
    fn a_step_that_stalled_part_of_the_way_does_not_set_the_notch_size() {
        // Stalled on the second step, at 33 px of 267: no agreement, one notch again.
        let mut m = Mover::new(Route::WheelMessage);
        assert_eq!(m.plan(0.0, 272.0, 816.0), Ok(Plan::Wheel(1)));
        m.landed(267.0, false);
        assert_eq!(m.plan(267.0, 539.0, 816.0), Ok(Plan::Wheel(1)));
        m.landed(300.0, false);
        assert_eq!(m.per_notch(), None);
        assert_eq!(m.plan(300.0, 572.0, 816.0), Ok(Plan::Wheel(1)));
        // The rest of the stalled step and this one arrive together: no agreement either.
        m.landed(801.0, false);
        assert_eq!(m.per_notch(), None);
        assert_eq!(m.plan(801.0, 1073.0, 816.0), Ok(Plan::Wheel(1)));
        m.landed(1068.0, false);
        assert_eq!(m.plan(1068.0, 1340.0, 816.0), Ok(Plan::Wheel(1)));
        m.landed(1335.0, false);
        assert_eq!(m.per_notch(), Some(267.0));
        // Known: a later stall (8 px) changes nothing. Before, it made the next step send
        // thirty-four notches.
        assert_eq!(m.plan(1335.0, 1607.0, 816.0), Ok(Plan::Wheel(1)));
        m.landed(1343.0, false);
        assert_eq!(m.per_notch(), Some(267.0));
        assert_eq!(m.plan(1343.0, 1615.0, 816.0), Ok(Plan::Wheel(1)));
    }

    /// A step that stands short of where it should end is looked at for longer, a whole one
    /// never. A page that keeps stopping short (it snaps to its sections) costs that twice.
    #[test]
    fn a_step_that_stands_short_needs_a_longer_rest() {
        let mut m = Mover::new(Route::WheelMessage);
        assert_eq!(m.rest(0.0, true, 816.0), Duration::ZERO, "nothing sent");
        let _ = m.plan(0.0, 272.0, 816.0);
        assert_eq!(m.rest(0.0, true, 816.0), Duration::ZERO, "has not begun");
        assert_eq!(m.rest(20.0, false, 816.0), BARELY_MOVED);
        assert_eq!(m.rest(267.0, false, 816.0), Duration::ZERO);
        m.landed(267.0, false);
        let _ = m.plan(267.0, 539.0, 816.0);
        assert_eq!(
            m.rest(300.0, false, 816.0),
            STALLED,
            "against the first step"
        );
        assert_eq!(m.rest(533.0, false, 816.0), Duration::ZERO);
        m.landed(533.0, false);
        // Back up by one notch: the same the other way round.
        let _ = m.plan(533.0, 400.0, 816.0);
        assert_eq!(m.rest(500.0, false, 816.0), STALLED);
        assert_eq!(m.rest(266.0, false, 816.0), Duration::ZERO);
        m.landed(266.0, false);
        // The content ends inside the step.
        let _ = m.plan(266.0, 538.0, 816.0);
        assert_eq!(m.rest(300.0, true, 816.0), Duration::ZERO);
        m.landed(300.0, true);
        for from in [300.0, 400.0] {
            let _ = m.plan(from, from + 272.0, 816.0);
            assert_eq!(m.rest(from + 100.0, false, 816.0), STALLED);
            m.landed(from + 100.0, false);
        }
        let _ = m.plan(500.0, 772.0, 816.0);
        assert_eq!(
            m.rest(600.0, false, 816.0),
            Duration::ZERO,
            "it stops short by itself"
        );
    }

    /// A step cut short by the end of the content teaches nothing, and neither does one
    /// that did not move.
    #[test]
    fn a_step_at_the_end_of_the_content_does_not_change_the_notch_size() {
        let mut m = Mover::new(Route::WheelMessage);
        let _ = m.plan(0.0, 300.0, 900.0);
        m.landed(133.0, false);
        let _ = m.plan(133.0, 433.0, 900.0);
        m.landed(180.0, true);
        let _ = m.plan(180.0, 300.0, 900.0);
        m.landed(180.0, false);
        assert_eq!(m.per_notch(), None);
        let _ = m.plan(0.0, 300.0, 900.0);
        m.landed(133.0, false);
        assert_eq!(m.per_notch(), Some(133.0));
    }

    #[test]
    fn a_notch_longer_than_a_step_may_go_is_refused() {
        let mut m = Mover::new(Route::WheelInput);
        let _ = m.plan(0.0, 300.0, 900.0);
        m.landed(1000.0, false);
        let _ = m.plan(1000.0, 1300.0, 900.0);
        m.landed(2000.0, false);
        assert_eq!(m.plan(2000.0, 2300.0, 900.0), Err(MoveError::StepTooLarge));
    }

    /// Two notches down at (640, 446): the turn is -240 in the high word, the point packed
    /// as two 16-bit values, also left of or above the primary monitor.
    #[test]
    fn wheel_messages_carry_the_turn_and_the_screen_point() {
        let (w, l) = wheel_params(2, Point { x: 640, y: 446 });
        assert_eq!((w >> 16) as u16 as i16, -240);
        assert_eq!(w & 0xffff, 0);
        assert_eq!((l as u32 & 0xffff) as i16, 640);
        assert_eq!(((l as u32) >> 16) as i16, 446);
        let (w, l) = wheel_params(-1, Point { x: -1920, y: -30 });
        assert_eq!((w >> 16) as u16 as i16, 120);
        assert_eq!((l as u32 & 0xffff) as i16, -1920);
        assert_eq!(((l as u32) >> 16) as i16, -30);
    }
}
