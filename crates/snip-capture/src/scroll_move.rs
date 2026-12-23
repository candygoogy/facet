//! Moving the scrolled part for the scrolling capture, three ways behind one interface.
//!
//! 1. [`Route::Percent`]: UI Automation's `SetScrollPercent`. Exact, no input, no pointer.
//!    UI Automation can wait two seconds inside the call before it reaches the provider
//!    (seen with Edge and with a WPF scroll viewer on a desktop that is not shown, r1222), so
//!    the run's first move is made with it on a thread of its own and timed
//!    ([`timed_percent`]), and the route is kept only when that call returned at once. A
//!    call that "moves nothing" is no test: Chromium takes `SetScrollPercent(-1, -1)`, which
//!    should leave both axes alone, as "to the top" (seen with Edge 159).
//! 2. [`Route::WheelMessage`]: `WM_MOUSEWHEEL` posted to the part's own window. No real
//!    input: the pointer is neither read nor moved and the focus stays where it is. The
//!    distance of one notch belongs to the app and the user's wheel setting, so the first
//!    step sends one notch and later steps are sized from what it moved.
//! 3. [`Route::WheelInput`]: real wheel input, for parts that take neither. Off unless the
//!    caller allows it, and only while the pointer rests inside the part: Facet never moves
//!    the pointer.
//!
//! [`Mover`] holds the choice and the step sizes and is pure; the Windows calls sit behind
//! [`Wheel`] so tests drive it with a fake.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect};

use crate::scroll_report::{READ_DEADLINE, ScrollReader};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowThreadProcessId, PostMessageW, WM_MOUSEWHEEL, WindowFromPoint,
};

/// One wheel notch (`WHEEL_DELTA`).
const NOTCH: i32 = 120;
/// The run's first `SetScrollPercent` must return within this for the percent route.
pub const PERCENT_FAST: Duration = Duration::from_millis(150);
/// The most notches one step sends.
const MAX_NOTCHES: i32 = 40;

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
}

/// What the session does for one move.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Plan {
    /// The run's first move: `SetScrollPercent` to this physical position on a thread of
    /// its own, timed ([`timed_percent`]). The caller does not wait for it.
    Trial(f64),
    /// Call `SetScrollPercent` with the percent of this physical position.
    Percent(f64),
    /// Send this many notches: above zero scrolls down.
    Wheel(i32),
}

/// What is known of the percent route in this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Percent {
    /// Not tried yet: the first move tries it.
    Untried,
    /// The first move is under way and its call has not returned.
    Trying,
    /// How long the first move's call took.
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

/// How the next move is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// With `SetScrollPercent` on its own thread, timed: it decides the route.
    Trial,
    /// On this route from here on.
    Route(Route),
}

/// The first way that can be used, in the order exact, no input, input. The percent route
/// is tried once and kept only when its call returned within [`PERCENT_FAST`]; while that
/// call has not returned it counts as slow.
pub fn choose(routes: Routes) -> Option<Choice> {
    match routes.percent {
        Percent::Untried => Some(Choice::Trial),
        Percent::Took(d) if d <= PERCENT_FAST => Some(Choice::Route(Route::Percent)),
        Percent::Trying | Percent::Took(_) => {
            if routes.wheel_message {
                Some(Choice::Route(Route::WheelMessage))
            } else if routes.wheel_input {
                Some(Choice::Route(Route::WheelInput))
            } else {
                None
            }
        }
    }
}

/// The route in use and, for the wheel routes, what one notch moves.
#[derive(Debug, Clone)]
pub struct Mover {
    route: Route,
    /// Physical pixels one notch moved, once a step has shown it.
    per_notch: Option<f64>,
    /// The step still to be measured: notches sent and the position they left from.
    sent: Option<(i32, f64)>,
}

impl Mover {
    /// A mover on `route`.
    pub fn new(route: Route) -> Mover {
        Mover {
            route,
            per_notch: None,
            sent: None,
        }
    }

    /// The route in use.
    pub fn route(&self) -> Route {
        self.route
    }

    /// Physical pixels one notch moves, once known.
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
            Some(px) => ((-distance / px).ceil() as i32).max(1),
        }
        .min(MAX_NOTCHES);
        let signed = if distance > 0.0 { notches } else { -notches };
        self.sent = Some((signed, from));
        Ok(Plan::Wheel(signed))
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
        self.per_notch = Some(moved / f64::from(notches.abs()));
    }
}

/// Sends wheel notches to the part.
pub trait Wheel {
    /// `notches` above zero scrolls down, below zero up.
    fn send(&mut self, notches: i32) -> Result<(), MoveError>;
}

/// [`Route::WheelMessage`]: `WM_MOUSEWHEEL` posted to the window under the picked point,
/// which is where Windows sends a real wheel turn with the pointer there.
#[derive(Debug, Clone, Copy)]
pub struct MessageWheel {
    hwnd: isize,
    point: Point,
}

impl MessageWheel {
    /// The window of process `pid` under `point` (physical screen pixels). `None` when
    /// another process's window is there: its page is not the one picked. Call it before
    /// any window of Facet's own covers the point.
    pub fn at(point: Point, pid: u32) -> Option<MessageWheel> {
        // SAFETY: plain window queries; a window that closes in between makes them fail.
        unsafe {
            let hwnd = WindowFromPoint(POINT {
                x: point.x,
                y: point.y,
            });
            if hwnd.is_invalid() {
                return None;
            }
            let mut owner = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&raw mut owner));
            (owner == pid).then_some(MessageWheel {
                hwnd: hwnd.0 as isize,
                point,
            })
        }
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

/// Moves the scrolled part under `point` to `position` (physical pixels from the top of
/// its content) with `SetScrollPercent`, on a thread of its own, and tells how long the call
/// took when it returns, which can be two seconds later. Nothing arrives when no part there
/// scrolls or the call fails: the percent route is then not taken.
pub fn timed_percent(point: Point, position: f64) -> Receiver<Duration> {
    let (tx, rx) = channel();
    // Without a thread there is no answer, and the percent route is not taken.
    let _ = std::thread::Builder::new()
        .name("snip-scroll-trial".into())
        .spawn(move || {
            // SAFETY: COM for this new thread, left again below when it was entered.
            let entered = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            if let Some(took) = time_percent(point, position) {
                let _ = tx.send(took);
            }
            if entered {
                // SAFETY: pairs with the successful CoInitializeEx above; every COM object
                // of this thread was dropped inside `time_percent`.
                unsafe { CoUninitialize() };
            }
        });
    rx
}

/// How long `SetScrollPercent` to `position` takes on the innermost vertically scrollable
/// part under `point`.
fn time_percent(point: Point, position: f64) -> Option<Duration> {
    let reader = ScrollReader::new().ok()?;
    let owner = reader.owner_at(point)?;
    let report = reader.read(&owner, Instant::now() + READ_DEADLINE).ok()?;
    let percent = report.percent_for(position)?;
    let start = Instant::now();
    reader.scroll_to(&owner, percent).ok()?;
    Some(start.elapsed())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn the_percent_route_is_tried_once_and_kept_only_when_its_call_came_back_fast() {
        use Choice::Route as On;
        // Nothing known yet: the first move tries it, whatever else there is.
        assert_eq!(
            choose(routes(Percent::Untried, true, true)),
            Some(Choice::Trial)
        );
        assert_eq!(
            choose(routes(took(3), true, true)),
            Some(On(Route::Percent))
        );
        // Two seconds inside UI Automation, or no answer yet: wheel messages instead.
        assert_eq!(
            choose(routes(took(2010), true, true)),
            Some(On(Route::WheelMessage))
        );
        assert_eq!(
            choose(routes(Percent::Trying, true, false)),
            Some(On(Route::WheelMessage))
        );
        // Real input comes last and only when allowed.
        assert_eq!(
            choose(routes(Percent::Trying, false, true)),
            Some(On(Route::WheelInput))
        );
        assert_eq!(choose(routes(took(2010), false, false)), None);
    }

    #[test]
    fn a_percent_move_asks_for_the_target_itself() {
        let mut m = Mover::new(Route::Percent);
        assert_eq!(m.plan(100.0, 400.0, 900.0), Ok(Plan::Percent(400.0)));
        assert!(m.route().exact());
    }

    /// The first wheel step sends one notch and measures it; later steps send as many
    /// whole notches as stay at or before the target, and a step back passes it.
    #[test]
    fn wheel_steps_are_sized_from_what_one_notch_moved() {
        let mut m = Mover::new(Route::WheelMessage);
        assert_eq!(m.plan(0.0, 300.0, 900.0), Ok(Plan::Wheel(1)));
        m.landed(133.0, false);
        assert_eq!(m.per_notch(), Some(133.0));
        // 300 px wanted: two notches (266 px), never three.
        assert_eq!(m.plan(133.0, 433.0, 900.0), Ok(Plan::Wheel(2)));
        m.landed(399.0, false);
        assert_eq!(m.per_notch(), Some(133.0));
        // Less than one notch wanted: still one, or the run would stand still.
        assert_eq!(m.plan(399.0, 450.0, 900.0), Ok(Plan::Wheel(1)));
        m.landed(532.0, false);
        // Back up to 399: one notch reaches it exactly; to 300: two, passing it.
        assert_eq!(m.plan(532.0, 399.0, 900.0), Ok(Plan::Wheel(-1)));
        m.landed(399.0, false);
        assert_eq!(m.plan(399.0, 200.0, 900.0), Ok(Plan::Wheel(-2)));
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
        assert_eq!(m.per_notch(), Some(133.0));
        let _ = m.plan(180.0, 300.0, 900.0);
        m.landed(180.0, false);
        assert_eq!(m.per_notch(), Some(133.0));
    }

    #[test]
    fn a_notch_longer_than_a_step_may_go_is_refused() {
        let mut m = Mover::new(Route::WheelInput);
        let _ = m.plan(0.0, 300.0, 900.0);
        m.landed(1000.0, false);
        assert_eq!(m.plan(1000.0, 1300.0, 900.0), Err(MoveError::StepTooLarge));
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
