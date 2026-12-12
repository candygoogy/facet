//! Keeps a window that just took the foreground in front for a moment, against a program
//! that takes it back with no input from the user: an editor opened by a click on a
//! notification in the notification centre, which Windows gives the foreground (the editor
//! was in front right after opening, 2026-12-12), and which the shell then put behind the
//! window that was active before, once its flyout had closed.
//!
//! For [`GUARD`] after [`start`], an out-of-context WinEvent hook hears every change of the
//! foreground window ([`SetWinEventHook`] for `EVENT_SYSTEM_FOREGROUND` with
//! `WINEVENT_OUTOFCONTEXT`, as [`crate::on_top`] does: nothing is loaded into another
//! program, the events come to this thread's message loop). When another program's window
//! takes the foreground and the user has given no input at all since the guard started
//! (`GetLastInputInfo`'s tick is still the one read at the start: a click, a key, even a
//! mouse move ends the right to take it back), the window takes it back once
//! ([`crate::try_foreground`]). Anything the user did wins: the guard never takes the
//! foreground back after input. A one-shot thread timer ends the guard; so does [`end`]
//! when the window closes. Nothing runs between events, and nothing is there outside a
//! guard.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId,
    IsWindow, KillTimer, OBJID_WINDOW, SetTimer, WINEVENT_OUTOFCONTEXT,
};

/// How long after [`start`] a foreground taken with no input is taken back. The shell
/// hands the foreground back to the window active before only once the notification
/// centre's flyout has closed: on 2026-12-12 nothing had moved it 330 ms after the editor
/// opened, yet the editor ended up behind. 1.5 s covers the flyout's close with room to
/// spare; any input from the user ends the guard sooner.
pub const GUARD: Duration = Duration::from_millis(1500);

/// What the guard does when the foreground window changes ([`decide`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// No foreground window (a switch under way), the guarded window itself, or another of
    /// this program's windows (the editor's own dialogs): nothing to do, keep watching.
    Keep,
    /// Another program's window took it, inside [`GUARD`], with no input since the start
    /// and no retake yet: take it back, once.
    Retake,
    /// Taken after input from the user: theirs. The guard ends.
    UserActed,
    /// Taken again after the one retake: left there. The guard ends.
    AlreadyRetaken,
    /// Taken after [`GUARD`] (the timer not handled yet): left there. The guard ends.
    Expired,
}

impl Verdict {
    /// Whether the guard ends with this verdict.
    fn ends(self) -> bool {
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

/// The guard under way, with its hook and timer.
#[derive(Debug)]
struct Watch {
    guard: Guard,
    started: Instant,
    hook: HWINEVENTHOOK,
    timer: usize,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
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
    WATCH.with(|w| {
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
            });
        }
    });
    debug!("front guard: started");
}

/// `window` closes: its guard, if one is under way, ends.
pub fn end(window: HWND) {
    let mine = WATCH.with(|w| {
        w.try_borrow().is_ok_and(|w| {
            w.as_ref()
                .is_some_and(|w| w.guard.window == window.0 as isize)
        })
    });
    if mine {
        end_any("window closed");
    }
}

/// Ends the guard under way, if any: removes its hook and its timer.
fn end_any(why: &'static str) {
    let Some(watch) = WATCH.with(|w| w.try_borrow_mut().ok().and_then(|mut w| w.take())) else {
        return;
    };
    // SAFETY: the hook and the thread timer set by `start`, on this thread.
    unsafe {
        let _ = UnhookWinEvent(watch.hook);
        let _ = KillTimer(None, watch.timer);
    }
    debug!(
        why,
        retaken = watch.guard.retaken,
        ms = watch.started.elapsed().as_secs_f64() * 1000.0,
        "front guard: ended"
    );
}

/// The timer's procedure: the guard's time is up.
unsafe extern "system" fn on_timer(_hwnd: HWND, _msg: u32, _id: usize, _time: u32) {
    end_any("time up");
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

/// The foreground window changed: what [`decide`] says is done and logged. It reads the
/// foreground window now, not the event's: a later change brings an event of its own.
fn foreground_changed() {
    let Some((guard, started)) = WATCH.with(|w| {
        w.try_borrow()
            .ok()
            .and_then(|w| w.as_ref().map(|w| (w.guard, w.started)))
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
    // Unreadable, the input counts as given: never take the foreground back blind.
    let last_input = last_input_tick().unwrap_or(guard.input_at_start.wrapping_add(1));
    let verdict = decide(
        &guard,
        elapsed,
        last_input,
        foreground,
        crate::on_top::of_this_process,
    );
    if verdict == Verdict::Keep {
        return;
    }
    let after_ms = elapsed.as_secs_f64() * 1000.0;
    let from_class = class_name(foreground);
    let from_exe = exe_name(foreground);
    match verdict {
        Verdict::Retake => {
            WATCH.with(|w| {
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
                    from_class,
                    from_exe,
                    "front guard: foreground taken back, no input since the open"
                );
            } else {
                warn!(
                    after_ms,
                    from_class,
                    from_exe,
                    ?front,
                    "front guard: foreground moved away with no input; taking it back failed"
                );
            }
        }
        Verdict::UserActed => info!(
            after_ms,
            from_class,
            from_exe,
            "front guard: foreground moved away after input; left to the user"
        ),
        Verdict::AlreadyRetaken => info!(
            after_ms,
            from_class,
            from_exe,
            "front guard: foreground taken again after the one retake; left there"
        ),
        Verdict::Expired | Verdict::Keep => debug!(
            after_ms,
            from_class, from_exe, "front guard: foreground moved away after the guard's time"
        ),
    }
    if verdict.ends() {
        end_any(match verdict {
            Verdict::UserActed => "input",
            Verdict::AlreadyRetaken => "taken again",
            _ => "time up",
        });
    }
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
        assert!(!Verdict::Retake.ends());
        assert!(Verdict::UserActed.ends() && Verdict::AlreadyRetaken.ends());
    }
}
