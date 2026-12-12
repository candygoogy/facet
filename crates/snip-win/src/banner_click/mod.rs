//! Clicks on another program's notification banner go to the capture overlay.
//!
//! The shell draws notification banners in a band above every normal window, the
//! overlay's included. The overlay's frozen picture already shows the banner, but the live
//! banner takes the press, so a selection cannot start on it. While the overlay is open and
//! a banner is on screen, [`BannerClick`] runs a low-level mouse hook on a thread of its
//! own: a main-button press inside the banner's rectangle is swallowed and handed to the
//! overlay as a posted message, and so is its release, wherever it lands; while that press
//! lasts, the moves over the banner (which the overlay does not hear) are handed on too.
//! The banner stays painted until it times out.
//!
//! Nothing runs unless a banner is found ([`find_banner`]), and the mouse hook is removed
//! as soon as the banner leaves (a WinEvent for its window) or the overlay closes (drop).
//! The banner window is recognised by its class and its process
//! (`Windows.UI.Core.CoreWindow` of `ShellExperienceHost.exe`, uncloaked, with a size);
//! none of that is documented, so if Windows changes it nothing is found and everything
//! behaves as before.

mod gate;

use std::cell::RefCell;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use snip_geometry::{Point, Rect};
use tracing::{info, warn};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, CallNextHookEx, DispatchMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY,
    EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_UNCLOAKED, FindWindowExW,
    GetMessageW, GetWindowRect, GetWindowThreadProcessId, HC_ACTION, HHOOK, IsWindowVisible, MSG,
    MSLLHOOKSTRUCT, OBJID_WINDOW, PM_NOREMOVE, PeekMessageW, PostMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_APP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_QUIT, WM_USER,
};
use windows::core::{PCWSTR, w};

use crate::WinError;
use gate::{Gate, MouseEv, Verdict};

/// The banner host's window class (Windows 11 24H2 to 26300, measured 2026-12-12).
const BANNER_CLASS: &str = "Windows.UI.Core.CoreWindow";
/// The banner host's program.
const BANNER_EXE: &str = "ShellExperienceHost.exe";
/// At most this many windows of the class are looked at.
const MAX_CANDIDATES: usize = 64;
/// Posted by the hook thread to itself: the mouse hook is installed or removed as the
/// banner now is (from the hook's callback, which must not remove its own hook).
const WM_SYNC: u32 = WM_APP + 1;
/// Timings kept per event kind for the median; past them only the count and the maximum.
const MOVE_SAMPLES: usize = 16_384;
const BUTTON_SAMPLES: usize = 512;

/// Another program's notification banner on screen, as [`find_banner`] found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannerWindow {
    /// Its window.
    pub hwnd: isize,
    /// Its window class.
    pub class: &'static str,
    /// Its program's file name.
    pub exe: String,
    /// Its process.
    pub pid: u32,
    /// Its window's thread.
    pub thread: u32,
    /// Where it is, in physical screen pixels.
    pub rect: Rect,
}

/// The notification banner on screen now, if there is one. A few window queries (each
/// window of the banner host's class is checked for being shown, sized and uncloaked
/// before its process is opened); `None` when no banner shows or the shell's window is not
/// the one this knows.
pub fn find_banner() -> Option<BannerWindow> {
    let mut after: Option<HWND> = None;
    for _ in 0..MAX_CANDIDATES {
        // SAFETY: both strings are static and NUL-terminated; `after` is a window handle
        // from the previous call (or none), which is all the call reads.
        let h = unsafe {
            FindWindowExW(
                None,
                after,
                w!("Windows.UI.Core.CoreWindow"),
                PCWSTR::null(),
            )
        }
        .ok()?;
        after = Some(h);
        if let Some(found) = banner_of(h) {
            return Some(found);
        }
    }
    None
}

/// `h` as the banner host showing a banner, or `None`.
fn banner_of(h: HWND) -> Option<BannerWindow> {
    // SAFETY: plain call; any handle value is accepted.
    if !unsafe { IsWindowVisible(h) }.as_bool() {
        return None;
    }
    let rect = window_rect(h)?;
    if is_cloaked(h) {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: `pid` is a live local.
    let thread = unsafe { GetWindowThreadProcessId(h, Some(&raw mut pid)) };
    if thread == 0 {
        return None;
    }
    // SAFETY: plain call; the handle is owned below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    // SAFETY: a handle just returned, owned by nothing else.
    let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
    let path = crate::process::image_path(&process)?;
    let exe = path.file_name()?.to_string_lossy().into_owned();
    exe.eq_ignore_ascii_case(BANNER_EXE)
        .then_some(BannerWindow {
            hwnd: h.0 as isize,
            class: BANNER_CLASS,
            exe,
            pid,
            thread,
            rect,
        })
}

/// The window's rectangle when it has one; `None` when the call fails or it is empty (the
/// banner host keeps a height of 0 while no banner shows).
fn window_rect(h: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: `r` is a live local.
    unsafe { GetWindowRect(h, &raw mut r) }.ok()?;
    let rect = Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    (!rect.is_empty()).then_some(rect)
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

/// Where the banner is now, if it still shows: two queries.
fn banner_now(h: HWND) -> Option<Rect> {
    // SAFETY: plain call; any handle value is accepted.
    if !unsafe { IsWindowVisible(h) }.as_bool() || is_cloaked(h) {
        return None;
    }
    window_rect(h)
}

/// The messages the hook posts to the overlay's window. Each press and release carries its
/// point in physical screen pixels in `lParam` ([`unpack_point`]); a move carries nothing:
/// the overlay takes the latest with [`BannerClick::take_move`].
#[derive(Debug, Clone, Copy)]
pub struct FeedMessages {
    /// A main-button press on the banner.
    pub down: u32,
    /// Its release.
    pub up: u32,
    /// The pointer moved over the banner during that press.
    pub moved: u32,
}

/// `p` as a message's `lParam`.
fn pack_point(p: Point) -> u64 {
    u64::from(p.x as u32) | (u64::from(p.y as u32) << 32)
}

/// The point in a press's or release's `lParam` from [`BannerClick`].
pub fn unpack_point(lp: isize) -> Point {
    let v = lp as u64;
    Point {
        x: v as u32 as i32,
        y: (v >> 32) as u32 as i32,
    }
}

/// Shared by the hook thread and the overlay.
struct Shared {
    /// A move message is on its way and not yet taken.
    move_pending: AtomicBool,
    /// The latest fed move ([`pack_point`]).
    move_at: AtomicU64,
}

/// The banner-click hook for one overlay. Dropping it ends the hook thread (without
/// waiting for it), which removes its hooks.
pub struct BannerClick {
    thread_id: u32,
    shared: Arc<Shared>,
}

impl BannerClick {
    /// Starts the hook thread for `banner`, posting what it takes to the overlay's window
    /// `target` as `messages`. Returns once the mouse hook is installed.
    pub fn install(
        banner: &BannerWindow,
        target: isize,
        messages: FeedMessages,
    ) -> Result<Self, WinError> {
        let shared = Arc::new(Shared {
            move_pending: AtomicBool::new(false),
            move_at: AtomicU64::new(0),
        });
        let run = Run {
            gate: Gate::new(banner.rect),
            banner: banner.hwnd,
            banner_pid: banner.pid,
            banner_thread: banner.thread,
            target,
            messages,
            shared: Arc::clone(&shared),
            mouse: None,
            thread_id: 0,
            moves: Timings::new(MOVE_SAMPLES),
            buttons: Timings::new(BUTTON_SAMPLES),
            fed_presses: 0,
            installed_at: None,
        };
        let (ready_tx, ready_rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("snip-banner-click".into())
            .spawn(move || hook_thread(run, &ready_tx))
            .map_err(|_| WinError::failed("banner click: start the hook thread"))?;
        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(BannerClick { thread_id, shared }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(WinError::failed("banner click: the hook thread ended")),
        }
    }

    /// The latest point of the fed press over the banner, once per move message.
    pub fn take_move(&self) -> Option<Point> {
        self.shared
            .move_pending
            .swap(false, Ordering::AcqRel)
            .then(|| unpack_point(self.shared.move_at.load(Ordering::Acquire) as isize))
    }
}

impl Drop for BannerClick {
    fn drop(&mut self) {
        // Not joined: the overlay's close must not wait. The thread removes its hooks and
        // ends at this message.
        // SAFETY: posting a message to a thread id is safe whatever the thread's state.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

/// How long the hook's callback took, per event.
struct Timings {
    count: u64,
    max: Duration,
    /// Nanoseconds, up to the capacity reserved at the start (the callback never allocates).
    samples: Vec<u32>,
}

impl Timings {
    fn new(capacity: usize) -> Self {
        Timings {
            count: 0,
            max: Duration::ZERO,
            samples: Vec::with_capacity(capacity),
        }
    }

    fn add(&mut self, d: Duration) {
        self.count += 1;
        self.max = self.max.max(d);
        if self.samples.len() < self.samples.capacity() {
            self.samples
                .push(u32::try_from(d.as_nanos()).unwrap_or(u32::MAX));
        }
    }

    /// The median, in microseconds; 0 with no event.
    fn p50_us(&mut self) -> f64 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let mid = self.samples.len() / 2;
        let (_, m, _) = self.samples.select_nth_unstable(mid);
        f64::from(*m) / 1000.0
    }

    fn max_us(&self) -> f64 {
        self.max.as_secs_f64() * 1e6
    }

    fn clear(&mut self) {
        self.count = 0;
        self.max = Duration::ZERO;
        self.samples.clear();
    }
}

/// The hook thread's state.
struct Run {
    gate: Gate,
    banner: isize,
    banner_pid: u32,
    banner_thread: u32,
    target: isize,
    messages: FeedMessages,
    shared: Arc<Shared>,
    /// The mouse hook's handle, while it is in.
    mouse: Option<isize>,
    thread_id: u32,
    moves: Timings,
    buttons: Timings,
    fed_presses: u32,
    installed_at: Option<Instant>,
}

impl Run {
    /// Installs the mouse hook while the gate wants it, removes it once it does not.
    fn sync_mouse_hook(&mut self) {
        match (self.gate.wants_hook(), self.mouse) {
            (true, None) => match install_mouse_hook() {
                Ok(h) => {
                    self.mouse = Some(h.0 as isize);
                    self.installed_at = Some(Instant::now());
                    let r = self.gate.banner().unwrap_or_default();
                    info!(
                        left = r.left,
                        top = r.top,
                        width = r.width(),
                        height = r.height(),
                        "banner click: mouse hook installed"
                    );
                }
                Err(e) => warn!("banner click: no mouse hook ({e}); the banner keeps its clicks"),
            },
            (false, Some(h)) => {
                // SAFETY: the hook installed on this thread; fails harmlessly if Windows
                // already removed it.
                let _ = unsafe { UnhookWindowsHookEx(HHOOK(h as *mut _)) };
                self.mouse = None;
                self.log_removed("the banner left");
            }
            _ => {}
        }
    }

    /// One line per installed hook: how long it was in and what its callback cost.
    fn log_removed(&mut self, why: &str) {
        let secs = self
            .installed_at
            .take()
            .map_or(0.0, |t| t.elapsed().as_secs_f64());
        let move_p50 = self.moves.p50_us();
        let button_p50 = self.buttons.p50_us();
        info!(
            why,
            secs = format!("{secs:.2}"),
            presses_fed = self.fed_presses,
            moves = self.moves.count,
            move_p50_us = format!("{move_p50:.2}"),
            move_max_us = format!("{:.2}", self.moves.max_us()),
            buttons = self.buttons.count,
            button_p50_us = format!("{button_p50:.2}"),
            button_max_us = format!("{:.2}", self.buttons.max_us()),
            "banner click: mouse hook removed"
        );
        self.moves.clear();
        self.buttons.clear();
        self.fed_presses = 0;
    }

    /// The banner window changed (`event`): its rectangle is read again, or it left.
    fn on_banner_event(&mut self, event: u32) {
        let rect = match event {
            EVENT_OBJECT_CLOAKED | EVENT_OBJECT_HIDE | EVENT_OBJECT_DESTROY => None,
            _ => banner_now(HWND(self.banner as *mut _)),
        };
        if rect != self.gate.banner() {
            self.gate.set_banner(rect);
        }
        self.sync_mouse_hook();
    }

    fn post(&self, msg: u32, lp: u64) -> bool {
        // SAFETY: posting to a window of this process is allowed from any thread; to one
        // destroyed since, the call fails, which is reported.
        unsafe {
            PostMessageW(
                Some(HWND(self.target as *mut _)),
                msg,
                WPARAM(0),
                LPARAM(lp as isize),
            )
        }
        .is_ok()
    }

    /// One mouse event; true to swallow it.
    fn on_mouse(&mut self, ev: MouseEv, p: Point) -> bool {
        if ev == MouseEv::LeftDown && self.gate.takes(p) {
            // Two queries, only for a press inside the banner's last known rectangle:
            // whether it still shows there.
            self.gate
                .set_banner(banner_now(HWND(self.banner as *mut _)));
            if !self.gate.wants_hook() {
                self.post_sync();
            }
        }
        match self.gate.on(ev, p) {
            Verdict::Pass => false,
            Verdict::PassFeedMove => {
                self.shared.move_at.store(pack_point(p), Ordering::Release);
                if !self.shared.move_pending.swap(true, Ordering::AcqRel)
                    && !self.post(self.messages.moved, 0)
                {
                    self.shared.move_pending.store(false, Ordering::Release);
                }
                false
            }
            Verdict::SwallowFeedDown => {
                if self.post(self.messages.down, pack_point(p)) {
                    self.fed_presses += 1;
                    true
                } else {
                    self.gate.feed_failed();
                    false
                }
            }
            Verdict::SwallowFeedUp => {
                let _ = self.post(self.messages.up, pack_point(p));
                if !self.gate.wants_hook() {
                    self.post_sync();
                }
                true
            }
        }
    }

    fn post_sync(&self) {
        // SAFETY: posting to this thread's own queue.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_SYNC, WPARAM(0), LPARAM(0)) };
    }
}

thread_local! {
    static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
}

fn install_mouse_hook() -> Result<HHOOK, WinError> {
    // SAFETY: no module name means this program's own module, which holds `mouse_proc`.
    let module = unsafe { GetModuleHandleW(None) }
        .map_err(|e| WinError::from_win("GetModuleHandleW", &e))?;
    // SAFETY: `mouse_proc` has the signature a WH_MOUSE_LL hook needs and lives as long as
    // the program.
    unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module.into()), 0) }
        .map_err(|e| WinError::from_win("SetWindowsHookExW", &e))
}

/// WinEvent hooks for the banner's window: shown or hidden, cloaked or not, moved.
fn install_event_hooks(pid: u32, thread: u32) -> Vec<HWINEVENTHOOK> {
    let ranges = [
        (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ];
    let mut hooks = Vec::with_capacity(ranges.len());
    for (min, max) in ranges {
        // SAFETY: out of context, so no module; `win_event` lives for the whole program.
        // Only the banner's process and thread: the events come to this thread, which runs
        // a message loop, without the shell waiting for it.
        let h = unsafe {
            SetWinEventHook(
                min,
                max,
                None,
                Some(win_event),
                pid,
                thread,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if h.is_invalid() {
            warn!(
                min,
                max, "banner click: no WinEvent hook; the banner is checked at each press only"
            );
        } else {
            hooks.push(h);
        }
    }
    hooks
}

fn hook_thread(mut run: Run, ready: &Sender<Result<u32, WinError>>) {
    // Every mouse event on the system waits for this thread's callback while the hook is
    // in, so it must run the moment one comes, even with every core busy (as the keyboard
    // hook's thread). It sleeps in GetMessageW otherwise.
    // SAFETY: the pseudo-handle of this thread.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    let mut msg = MSG::default();
    // SAFETY: `msg` is valid. Peeking creates this thread's message queue, so that
    // PostThreadMessageW works from the start.
    let _ = unsafe { PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE) };
    // SAFETY: plain call.
    run.thread_id = unsafe { GetCurrentThreadId() };
    let events = install_event_hooks(run.banner_pid, run.banner_thread);
    run.sync_mouse_hook();
    if run.mouse.is_none() {
        for h in events {
            // SAFETY: a hook set above, on this thread.
            let _ = unsafe { UnhookWinEvent(h) };
        }
        let _ = ready.send(Err(WinError::failed(
            "banner click: install the mouse hook",
        )));
        return;
    }
    let thread_id = run.thread_id;
    RUN.set(Some(run));
    let _ = ready.send(Ok(thread_id));

    // SAFETY: `msg` is valid for each call; the loop ends on WM_QUIT (0) or an error (-1).
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if msg.hwnd.is_invalid() && msg.message == WM_SYNC {
            RUN.with_borrow_mut(|r| {
                if let Some(r) = r {
                    r.sync_mouse_hook();
                }
            });
            continue;
        }
        // SAFETY: `msg` was filled in by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if let Some(mut run) = RUN.take()
        && let Some(h) = run.mouse.take()
    {
        // SAFETY: the hook installed on this thread.
        let _ = unsafe { UnhookWindowsHookEx(HHOOK(h as *mut _)) };
        run.log_removed("the overlay closed");
    }
    for h in events {
        // SAFETY: a hook set above, on this thread.
        let _ = unsafe { UnhookWinEvent(h) };
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lp.0 != 0 {
        // SAFETY: for HC_ACTION, lParam points to an MSLLHOOKSTRUCT valid during the call.
        let m = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        if decide(wp.0 as u32, m) {
            return LRESULT(1);
        }
    }
    // SAFETY: hands the hook's own arguments on unchanged.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// One mouse event through the gate; true to swallow it. A move with no fed press reads
/// the clock twice and returns: no call into Windows.
fn decide(msg: u32, m: &MSLLHOOKSTRUCT) -> bool {
    let started = Instant::now();
    RUN.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(run) = slot.as_mut() else {
            return false;
        };
        let ev = match msg {
            WM_MOUSEMOVE => MouseEv::Move,
            WM_LBUTTONDOWN => MouseEv::LeftDown,
            WM_LBUTTONUP => MouseEv::LeftUp,
            _ => MouseEv::Other,
        };
        let swallow = if ev == MouseEv::Move && !run.gate.fed() {
            false
        } else {
            run.on_mouse(
                ev,
                Point {
                    x: m.pt.x,
                    y: m.pt.y,
                },
            )
        };
        let took = started.elapsed();
        if ev == MouseEv::Move {
            run.moves.add(took);
        } else {
            run.buttons.add(took);
        }
        swallow
    })
}

/// The WinEvent hooks' callback, on the hook thread while it handles messages.
unsafe extern "system" fn win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    RUN.with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && let Some(run) = slot.as_mut()
            && run.banner == hwnd.0 as isize
        {
            run.on_banner_event(event);
        }
    });
}
