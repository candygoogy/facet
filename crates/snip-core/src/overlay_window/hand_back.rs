//! Giving the foreground back after a confirm (Copy, Pin, a colour or text copied), once
//! Core has delivered the result ([`super::Overlay::hand_back_now`]: on the clipboard, never
//! ahead of it) and while the overlay still fades out: the Windows notification no longer
//! waits for the fade (a full-screen window in front made Windows report "busy" for its
//! 350 ms), and keys typed right after a capture reach the program underneath. `SetForegroundWindow` runs on a
//! helper thread, which waits for the other program's activation; the UI thread only
//! answers its own windows' deactivation messages, so the fade's frames are not held up
//! (on the UI thread the call stalled it for 4 to 5 ms, `b7143c8`). The process owns the
//! foreground window, so any of its threads may set it.
//!
//! On by default; `SNIP_KEEP_FG=1` keeps the foreground on the fading overlay until it
//! hides, as before (for the on-screen A/B).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use snip_geometry::Rect;
use tracing::{info, warn};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, IsIconic,
    IsWindow, SetForegroundWindow, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use super::fade;

/// The environment variable that keeps the foreground on the fading overlay: `1`, `on`
/// or `true`.
const KEEP_VAR: &str = "SNIP_KEEP_FG";

/// Whether the fading overlay keeps the foreground until it hides ([`KEEP_VAR`]); read once.
pub(super) fn keep_from_env() -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    *KEEP.get_or_init(|| keeps(std::env::var(KEEP_VAR).ok().as_deref()))
}

/// The environment variable that keeps the fading windows at their monitor's size at the
/// hand-back: `0`, `off` or `false` (for the on-screen A/B of [`shrink_from_env`]).
const SHRINK_VAR: &str = "SNIP_HANDBACK_SHRINK";

/// Whether the hand-back makes the fading windows a pixel shorter ([`SHRINK_VAR`]); read
/// once. On by default.
pub(super) fn shrink_from_env() -> bool {
    static SHRINK: OnceLock<bool> = OnceLock::new();
    *SHRINK.get_or_init(|| crate::warm::switch_on(std::env::var(SHRINK_VAR).ok().as_deref()))
}

/// Makes, hidden, the edge strip of an overlay window over `monitor` with its layers
/// `stack` ([`snip_render::Layers::make_strip`]): a window one row tall over the monitor's
/// bottom row, topmost, a tool window, never activated and click-through, which can never
/// cover the monitor. `None` (logged) when it cannot be made: the hand-back then leaves the
/// overlay's size alone.
pub(super) fn make_strip(stack: &snip_render::Layers, monitor: Rect) -> Option<HWND> {
    let row = fade::strip_of(monitor);
    // SAFETY: plain calls; the class is the overlay's, registered with this module's
    // instance (its procedure leaves a window without a state pointer to Windows). The
    // window is destroyed with the overlay's (`destroy_windows`) or here on failure.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        CreateWindowExW(
            WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_NOACTIVATE
                | WS_EX_TRANSPARENT,
            super::CLASS,
            w!(""),
            WS_POPUP,
            row.left,
            row.top,
            row.right - row.left,
            row.bottom - row.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()?
    };
    if let Err(e) = stack.make_strip(hwnd.0 as isize) {
        warn!("overlay: no edge strip: {e}");
        // SAFETY: the window made above, with no other user.
        let _ = unsafe { DestroyWindow(hwnd) };
        return None;
    }
    Some(hwnd)
}

/// Off unless the variable says on.
fn keeps(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
    })
}

/// Counts the overlay's hides: a hand-back asked for before the windows hid is dropped,
/// so it never takes the foreground from the next capture (the windows are the same).
static HIDES: AtomicU64 = AtomicU64::new(0);

/// The overlay's windows hid (or are about to): hand-backs not done yet are dropped; the
/// hide gives the foreground back itself while it is still the overlay's.
pub(super) fn windows_hidden() {
    HIDES.fetch_add(1, Ordering::Relaxed);
}

/// One hand-back: give the foreground to `target` if it is still on one of `ours`.
struct Job {
    target: isize,
    ours: Vec<isize>,
    hides: u64,
    asked: Instant,
}

/// Asks the helper thread to give the foreground to `target`, the window it was taken
/// from, if it is still on one of the overlay's windows `ours` when the helper gets to
/// it (a click the user made elsewhere wins) and the overlay has not hidden since. The
/// default [`super::State`] hook; tests replace it.
pub(super) fn hand_back(target: isize, ours: Vec<isize>) {
    let job = Job {
        target,
        ours,
        hides: HIDES.load(Ordering::Relaxed),
        asked: Instant::now(),
    };
    // Without the helper the hide gives the foreground back.
    if let Some(tx) = helper() {
        let _ = tx.send(job);
    }
}

/// Starts the helper thread ahead, off the first confirm's way (the overlay's warm-up).
pub(super) fn start() {
    helper();
}

/// The helper thread's queue, the thread started the first time.
fn helper() -> Option<&'static Sender<Job>> {
    static HELPER: OnceLock<Option<Sender<Job>>> = OnceLock::new();
    HELPER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("facet-foreground".into())
                .spawn(move || {
                    for job in rx {
                        run(&job);
                    }
                })
                .map_err(|e| warn!("overlay: no foreground helper thread: {e}"))
                .ok()
                .map(|_| tx)
        })
        .as_ref()
}

/// On the helper thread: [`hand_back`]'s checks, then `SetForegroundWindow`.
fn run(job: &Job) {
    let waited_ms = ms_since(job.asked);
    if HIDES.load(Ordering::Relaxed) != job.hides {
        info!(
            waited_ms,
            "overlay: foreground hand-back dropped, the windows hid first"
        );
        return;
    }
    let target = HWND(job.target as *mut core::ffi::c_void);
    // SAFETY: plain Win32 queries and the foreground call; invalid or vanished handles fail
    // harmlessly.
    unsafe {
        let fg = GetForegroundWindow().0 as isize;
        if fg == 0 || !job.ours.contains(&fg) {
            info!(
                waited_ms,
                "overlay: foreground hand-back skipped, the foreground moved"
            );
            return;
        }
        if !IsWindow(Some(target)).as_bool() || IsIconic(target).as_bool() {
            return;
        }
        // A topmost window brought to the front now would cover the fade where it lies:
        // the hide gives it the foreground at the fade's end instead.
        if GetWindowLongPtrW(target, GWL_EXSTYLE) & WS_EX_TOPMOST.0 as isize != 0 {
            info!(
                waited_ms,
                "overlay: foreground hand-back left to the hide, the window is topmost"
            );
            return;
        }
        let started = Instant::now();
        let set = SetForegroundWindow(target).as_bool();
        let set_ms = ms_since(started);
        let handed = GetForegroundWindow() == target;
        // Set from another thread, the switch may end only once the program's own thread
        // has taken it: for the log, when it did (up to `SETTLE`), and what Windows then
        // says of notifications (5 = `QUNS_ACCEPTS_NOTIFICATIONS`).
        let mut handed_after_ms = handed.then_some(0.0);
        while handed_after_ms.is_none() && started.elapsed() < SETTLE {
            std::thread::sleep(Duration::from_millis(1));
            if GetForegroundWindow() == target {
                handed_after_ms = Some(ms_since(started));
            }
        }
        let quns = snip_win::notification::user_notification_state();
        info!(
            waited_ms,
            set_ms,
            after_confirm_ms = ms_since(job.asked),
            set,
            handed,
            handed_after_ms,
            quns,
            "overlay: foreground handed back"
        );
    }
}

/// How long the helper watches for the switch to end, for the log.
const SETTLE: Duration = Duration::from_millis(50);

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hand_back_is_on_unless_the_switch_keeps_the_foreground() {
        assert!(!keeps(None));
        assert!(!keeps(Some("0")));
        assert!(keeps(Some("1")));
        assert!(keeps(Some(" on ")));
        assert!(keeps(Some("TRUE")));
    }
}
