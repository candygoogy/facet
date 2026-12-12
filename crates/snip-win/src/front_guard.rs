//! Keeps a window that just took the foreground in front for a moment, against a program
//! that takes it back with no input from the user: an editor opened by a click on a
//! notification in the notification centre, which Windows gives the foreground (the editor
//! was in front right after opening, 2026-12-12), and which still ended up behind the
//! window that was active before.
//!
//! For [`GUARD`] after [`start`], an out-of-context WinEvent hook hears every change of the
//! foreground window ([`SetWinEventHook`] for `EVENT_SYSTEM_FOREGROUND` with
//! `WINEVENT_OUTOFCONTEXT`, as [`crate::on_top`] does: nothing is loaded into another
//! program, the events come to this thread's message loop). When another program's window
//! takes the foreground and the user has given no input at all since the guard started
//! (`GetLastInputInfo`'s tick is still the one read at the start: a click, a key, even a
//! mouse move ends the right to take it back), the window takes it back once
//! ([`crate::try_foreground`]). When [`GUARD`] is up, still with no input, the window is
//! checked once more: not in front, or in front but under another program's window (a
//! window raised without taking the foreground brings no event), it is brought to the top.
//! Anything the user did wins: the guard never acts after input. Until [`WATCH`] every
//! change is logged, so a window that goes behind later says what took its place. A
//! one-shot thread timer ends each stage; [`end`] ends it all when the window closes.
//! Nothing runs between events, and nothing is there outside a guard.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use tracing::{info, warn};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GW_HWNDPREV, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, HWND_TOP, IsIconic,
    IsWindow, IsWindowVisible, KillTimer, OBJID_WINDOW, SWP_NOMOVE, SWP_NOSIZE, SetTimer,
    SetWindowPos, WINEVENT_OUTOFCONTEXT, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

/// How long after [`start`] a foreground taken with no input is taken back. The shell
/// hands the foreground back to the window active before only once the notification
/// centre's flyout has closed: on 2026-12-12 nothing had moved it 330 ms after the editor
/// opened, yet the editor ended up behind. 1.5 s covers the flyout's close with room to
/// spare; any input from the user ends the guard sooner.
pub const GUARD: Duration = Duration::from_millis(1500);

/// How long after [`start`] the changes of the foreground are logged, acted on or not: a
/// window put behind after [`GUARD`] says by what.
pub const WATCH: Duration = Duration::from_secs(8);

/// What the guard does when the foreground window changes ([`decide`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// No foreground window (a switch under way), the guarded window itself, or another of
    /// this program's windows (the editor's own dialogs): nothing to do, keep watching.
    Keep,
    /// Another program's window took it, inside [`GUARD`], with no input since the start
    /// and no retake yet: take it back, once.
    Retake,
    /// Taken after input from the user: theirs. The guard stops acting.
    UserActed,
    /// Taken again after the one retake: left there. The guard stops acting.
    AlreadyRetaken,
    /// Taken after [`GUARD`] (the timer not handled yet): left there. The guard stops
    /// acting.
    Expired,
}

impl Verdict {
    /// Whether the guard stops acting with this verdict (it still logs until [`WATCH`]).
    fn stops(self) -> bool {
        !matches!(self, Verdict::Keep | Verdict::Retake)
    }
}

/// A guard under way, as [`decide`] reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Guard {
    /// The window kept in front.
    window: isize,
    /// `GetLastInputInfo`'s tick at the start: any other value later means input since.
    input_at_start: u32,
    /// The foreground was taken back once already.
    retaken: bool,
}

/// What to do when `foreground` (0 for none) has become the foreground window, `elapsed`
/// after the guard `g` started, with `last_input` the input tick now. `ours` tells this
/// program's windows; it is asked only for another window than the guarded one.
fn decide(
    g: &Guard,
    elapsed: Duration,
    last_input: u32,
    foreground: isize,
    ours: impl FnOnce(isize) -> bool,
) -> Verdict {
    if foreground == 0 || foreground == g.window || ours(foreground) {
        Verdict::Keep
    } else if elapsed >= GUARD {
        Verdict::Expired
    } else if last_input != g.input_at_start {
        Verdict::UserActed
    } else if g.retaken {
        Verdict::AlreadyRetaken
    } else {
        Verdict::Retake
    }
}

/// Whether the window is brought to the top when [`GUARD`] is up: still acting (no input,
/// no stop), and not in front or in front under another program's window.
fn bring_at_guard_end(acting: bool, input_since: bool, in_front: bool, covered: bool) -> bool {
    acting && !input_since && (!in_front || covered)
}

/// The guard under way, with its hook and timer.
#[derive(Debug)]
struct Watch {
    guard: Guard,
    started: Instant,
    hook: HWINEVENTHOOK,
    timer: usize,
    /// Still allowed to act: inside [`GUARD`], with no stopping verdict yet.
    acting: bool,
    /// The check when [`GUARD`] is up is done: the timer now ends the watch.
    checked: bool,
}

thread_local! {
    static WATCH_NOW: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

/// `GetLastInputInfo`'s tick, `None` when it cannot be read.
fn last_input_tick() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a LASTINPUTINFO with cbSize set, as the call requires.
    unsafe { GetLastInputInfo(&mut info) }
        .as_bool()
        .then_some(info.dwTime)
}

/// The foreground window now, as "class exe" for the log.
pub fn foreground_now() -> String {
    // SAFETY: plain call.
    describe(unsafe { GetForegroundWindow() }.0 as isize)
}

/// `window`, of this thread, is in front now (an editor that just opened and took the
/// foreground): for [`GUARD`], another program taking the foreground with no input from the
/// user gets it taken back once. Replaces a guard under way (the newest window is the one
/// the user expects in front).
pub fn start(window: HWND) {
    end_any("replaced");
    let Some(input_at_start) = last_input_tick() else {
        warn!("front guard: no input tick; not guarded");
        return;
    };
    // SAFETY: out of context, so no module; `on_event` lives for the whole program. Every
    // process and thread: the change to hear is another program's window. The events come
    // to this thread, which runs a message loop.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if hook.is_invalid() {
        warn!("front guard: no foreground hook; not guarded");
        return;
    }
    // SAFETY: a thread timer (no window) whose procedure lives for the whole program; its
    // WM_TIMER is dispatched by this thread's loop, which calls `on_timer`.
    let timer = unsafe { SetTimer(None, 0, GUARD.as_millis() as u32, Some(on_timer)) };
    if timer == 0 {
        // SAFETY: the hook set above, on this thread.
        let _ = unsafe { UnhookWinEvent(hook) };
        warn!("front guard: no timer; not guarded");
        return;
    }
    WATCH_NOW.with(|w| {
        if let Ok(mut w) = w.try_borrow_mut() {
            *w = Some(Watch {
                guard: Guard {
                    window: window.0 as isize,
                    input_at_start,
                    retaken: false,
                },
                started: Instant::now(),
                hook,
                timer,
                acting: true,
                checked: false,
            });
        }
    });
    info!("front guard: started");
}

/// `window` closes: its guard, if one is under way, ends.
pub fn end(window: HWND) {
    let mine = WATCH_NOW.with(|w| {
        w.try_borrow().is_ok_and(|w| {
            w.as_ref()
                .is_some_and(|w| w.guard.window == window.0 as isize)
        })
    });
    if mine {
        end_any("window closed");
    }
}

/// Ends the guard under way, if any: removes its hook and its timer, and logs where the
/// window stands.
fn end_any(why: &'static str) {
    let Some(watch) = WATCH_NOW.with(|w| w.try_borrow_mut().ok().and_then(|mut w| w.take())) else {
        return;
    };
    // SAFETY: the hook and the thread timer set by `start`, on this thread.
    unsafe {
        let _ = UnhookWinEvent(watch.hook);
        let _ = KillTimer(None, watch.timer);
    }
    let window = HWND(watch.guard.window as *mut _);
    // SAFETY: plain call.
    let in_front = unsafe { GetForegroundWindow() } == window;
    let covered_by = covering(window);
    info!(
        why,
        retaken = watch.guard.retaken,
        ms = watch.started.elapsed().as_secs_f64() * 1000.0,
        in_front,
        foreground = foreground_now(),
        ?covered_by,
        "front guard: ended"
    );
}

/// The timer's procedure: [`GUARD`] is up (the window is checked once more and the timer
/// set again for the rest of [`WATCH`]), or [`WATCH`] is.
unsafe extern "system" fn on_timer(_hwnd: HWND, _msg: u32, _id: usize, _time: u32) {
    let checked = WATCH_NOW.with(|w| {
        w.try_borrow()
            .ok()
            .and_then(|w| w.as_ref().map(|w| w.checked))
    });
    match checked {
        Some(false) => check_at_guard_end(),
        Some(true) => end_any("time up"),
        None => {}
    }
}

/// [`GUARD`] is up: the window, not in front or under another program's window with no
/// input from the user, is brought to the top; then only changes are logged, until
/// [`WATCH`].
fn check_at_guard_end() {
    let Some((guard, acting, old_timer)) = WATCH_NOW.with(|w| {
        w.try_borrow()
            .ok()
            .and_then(|w| w.as_ref().map(|w| (w.guard, w.acting, w.timer)))
    }) else {
        return;
    };
    let window = HWND(guard.window as *mut _);
    // SAFETY: plain call; a vanished handle answers false.
    if !unsafe { IsWindow(Some(window)) }.as_bool() {
        end_any("window gone");
        return;
    }
    let input_since = last_input_tick() != Some(guard.input_at_start);
    // SAFETY: plain call.
    let in_front = unsafe { GetForegroundWindow() } == window;
    let covered_by = covering(window);
    let bring = bring_at_guard_end(acting, input_since, in_front, !covered_by.is_empty());
    let front = bring.then(|| {
        let front = crate::try_foreground(guard.window);
        // SAFETY: our window, on this thread; moved to the top of its band only.
        let raised =
            unsafe { SetWindowPos(window, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE) }
                .is_ok();
        (front.ours, raised)
    });
    // SAFETY: plain call.
    let in_front_now = unsafe { GetForegroundWindow() } == window;
    info!(
        acting,
        input_since,
        in_front,
        foreground = foreground_now(),
        ?covered_by,
        brought = ?front,
        in_front_now,
        "front guard: checked when the guard's time was up"
    );
    // SAFETY: the thread timer set by `start`; a new one runs for the rest of WATCH.
    unsafe {
        let _ = KillTimer(None, old_timer);
    }
    let rest = WATCH.saturating_sub(GUARD).as_millis() as u32;
    // SAFETY: as in `start`.
    let timer = unsafe { SetTimer(None, 0, rest, Some(on_timer)) };
    if timer == 0 {
        end_any("no timer for the watch");
        return;
    }
    WATCH_NOW.with(|w| {
        if let Ok(mut w) = w.try_borrow_mut()
            && let Some(w) = w.as_mut()
        {
            w.timer = timer;
            w.acting = false;
            w.checked = true;
        }
    });
}

/// The hook's callback, on this thread while it handles messages.
unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND && id_object == OBJID_WINDOW.0 {
        foreground_changed();
    }
}

/// The foreground window changed: what [`decide`] says is done, and the change logged. It
/// reads the foreground window now, not the event's: a later change brings an event of its
/// own.
fn foreground_changed() {
    let Some((guard, started, acting)) = WATCH_NOW.with(|w| {
        w.try_borrow()
            .ok()
            .and_then(|w| w.as_ref().map(|w| (w.guard, w.started, w.acting)))
    }) else {
        return;
    };
    let window = HWND(guard.window as *mut _);
    // SAFETY: plain call; a vanished handle answers false.
    if !unsafe { IsWindow(Some(window)) }.as_bool() {
        end_any("window gone");
        return;
    }
    // SAFETY: plain call.
    let foreground = unsafe { GetForegroundWindow() }.0 as isize;
    let elapsed = started.elapsed();
    let after_ms = elapsed.as_secs_f64() * 1000.0;
    // Unreadable, the input counts as given: never take the foreground back blind.
    let last_input = last_input_tick().unwrap_or(guard.input_at_start.wrapping_add(1));
    let input_since = last_input != guard.input_at_start;
    let to = describe(foreground);
    if !acting {
        info!(
            after_ms,
            to,
            input_since,
            in_front = foreground == guard.window,
            "front guard: foreground changed; watching only"
        );
        return;
    }
    let verdict = decide(
        &guard,
        elapsed,
        last_input,
        foreground,
        crate::on_top::of_this_process,
    );
    match verdict {
        Verdict::Keep => info!(
            after_ms,
            to,
            in_front = foreground == guard.window,
            "front guard: foreground changed, to none or to this program; kept"
        ),
        Verdict::Retake => {
            WATCH_NOW.with(|w| {
                if let Ok(mut w) = w.try_borrow_mut()
                    && let Some(w) = w.as_mut()
                {
                    w.guard.retaken = true;
                }
            });
            let front = crate::try_foreground(guard.window);
            if front.ours {
                info!(
                    after_ms,
                    to, "front guard: foreground taken back, no input since the open"
                );
            } else {
                warn!(
                    after_ms,
                    to,
                    ?front,
                    "front guard: foreground moved away with no input; taking it back failed"
                );
            }
        }
        Verdict::UserActed => info!(
            after_ms,
            to, "front guard: foreground moved away after input; left to the user"
        ),
        Verdict::AlreadyRetaken => info!(
            after_ms,
            to, "front guard: foreground taken again after the one retake; left there"
        ),
        Verdict::Expired => info!(
            after_ms,
            to, "front guard: foreground moved away after the guard's time"
        ),
    }
    if verdict.stops() {
        WATCH_NOW.with(|w| {
            if let Ok(mut w) = w.try_borrow_mut()
                && let Some(w) = w.as_mut()
            {
                w.acting = false;
            }
        });
    }
}

/// Up to three other programs' windows above `window` in the z-order that overlap it, as
/// "class exe": shown, not minimized, not cloaked, not always on top (those stay above any
/// window) and not click-through.
fn covering(window: HWND) -> Vec<String> {
    let Some(mine) = frame(window) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut at = window;
    // A bound against a z-order that changes under the walk.
    for _ in 0..512 {
        // SAFETY: plain call; the end of the list or a vanished handle is an error.
        let Ok(above) = (unsafe { GetWindow(at, GW_HWNDPREV) }) else {
            break;
        };
        at = above;
        // SAFETY: plain calls; a vanished handle answers false or 0.
        let (shown, ex) = unsafe {
            (
                IsWindowVisible(above).as_bool() && !IsIconic(above).as_bool(),
                GetWindowLongW(above, GWL_EXSTYLE) as u32,
            )
        };
        if !shown
            || ex & (WS_EX_TOPMOST.0 | WS_EX_TRANSPARENT.0) != 0
            || is_cloaked(above)
            || crate::on_top::of_this_process(above.0 as isize)
        {
            continue;
        }
        if frame(above).is_some_and(|r| overlap(&r, &mine)) {
            found.push(describe(above.0 as isize));
            if found.len() == 3 {
                break;
            }
        }
    }
    found
}

/// Whether two rectangles share any area.
fn overlap(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

/// The visible frame of `h` (without the invisible resize borders), its window rectangle
/// when DWM cannot tell.
fn frame(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes one RECT to the pointer, whose size is
    // given.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    };
    if dwm.is_ok() {
        return Some(r);
    }
    // SAFETY: `r` is a live local.
    unsafe { GetWindowRect(h, &mut r) }.ok().map(|()| r)
}

fn is_cloaked(h: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: DWMWA_CLOAKED writes one u32 to the pointer, whose size is given.
    let read = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    read.is_ok() && cloaked != 0
}

/// `hwnd` as "class exe", for the log; "none" for no window.
fn describe(hwnd: isize) -> String {
    if hwnd == 0 {
        return "none".to_owned();
    }
    format!("{} {}", class_name(hwnd), exe_name(hwnd))
}

/// The window class of `hwnd`, for the log; empty when it cannot be read.
fn class_name(hwnd: isize) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: `buf` is a live local; an invalid handle returns 0.
    let len = unsafe { GetClassNameW(HWND(hwnd as *mut _), &mut buf) };
    String::from_utf16_lossy(buf.get(..len.max(0) as usize).unwrap_or_default())
}

/// The file name of the program that owns `hwnd` (no folder), for the log; empty when it
/// cannot be read.
fn exe_name(hwnd: isize) -> String {
    let mut pid = 0;
    // SAFETY: plain call; an invalid handle leaves `pid` 0.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    // SAFETY: plain query; the handle is closed before returning.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return String::new();
    };
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `process` is a valid handle; `buf` holds `len` UTF-16 code units.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    // SAFETY: `process` came from `OpenProcess` and is not used afterwards.
    let _ = unsafe { CloseHandle(process) };
    if !ok {
        return String::new();
    }
    let path = String::from_utf16_lossy(buf.get(..len as usize).unwrap_or_default());
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EDITOR: isize = 0x10;
    const OTHER: isize = 0x20;
    const TICK: u32 = 1_000;

    fn guard() -> Guard {
        Guard {
            window: EDITOR,
            input_at_start: TICK,
            retaken: false,
        }
    }

    const SOON: Duration = Duration::from_millis(400);

    /// The shell hands the foreground back to the window active before, with no input from
    /// the user: taken back.
    #[test]
    fn a_foreground_lost_with_no_input_inside_the_guard_is_taken_back() {
        assert_eq!(
            decide(&guard(), SOON, TICK, OTHER, |_| false),
            Verdict::Retake
        );
    }

    /// Any input since the start (a click elsewhere, Alt+Tab, a mouse move): the user's.
    #[test]
    fn input_since_the_start_leaves_the_foreground_to_the_user() {
        assert_eq!(
            decide(&guard(), SOON, TICK + 16, OTHER, |_| false),
            Verdict::UserActed
        );
        // The tick wraps after 49.7 days: a change is a change.
        let g = Guard {
            input_at_start: u32::MAX,
            ..guard()
        };
        assert_eq!(decide(&g, SOON, 3, OTHER, |_| false), Verdict::UserActed);
    }

    #[test]
    fn a_foreground_lost_after_the_guard_is_left_there() {
        assert_eq!(
            decide(&guard(), GUARD, TICK, OTHER, |_| false),
            Verdict::Expired
        );
    }

    /// One retake only: the program that takes it again keeps it.
    #[test]
    fn a_second_loss_is_left_there() {
        let g = Guard {
            retaken: true,
            ..guard()
        };
        assert_eq!(
            decide(&g, SOON, TICK, OTHER, |_| false),
            Verdict::AlreadyRetaken
        );
    }

    /// The window itself, this program's own windows (the editor's dialogs, another
    /// editor) and no window at all change nothing; the guard goes on.
    #[test]
    fn its_own_windows_and_no_window_keep_the_guard() {
        assert_eq!(
            decide(&guard(), SOON, TICK + 16, EDITOR, |_| panic!("not asked")),
            Verdict::Keep
        );
        assert_eq!(decide(&guard(), SOON, TICK, OTHER, |_| true), Verdict::Keep);
        assert_eq!(
            decide(&guard(), SOON, TICK, 0, |_| panic!("not asked")),
            Verdict::Keep
        );
        assert!(!Verdict::Retake.stops());
        assert!(Verdict::UserActed.stops() && Verdict::AlreadyRetaken.stops());
    }

    /// When the guard's time is up with no input: a window put under another program's
    /// window (raised without taking the foreground, so no event came) or out of the front
    /// is brought to the top; after input, or once the guard stopped acting, never.
    #[test]
    fn at_the_guard_end_a_covered_or_lost_window_is_brought_up_unless_the_user_acted() {
        assert!(bring_at_guard_end(true, false, true, true));
        assert!(bring_at_guard_end(true, false, false, false));
        assert!(!bring_at_guard_end(true, false, true, false));
        assert!(!bring_at_guard_end(true, true, false, true));
        assert!(!bring_at_guard_end(false, false, false, true));
    }
}
