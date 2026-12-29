//! Windows helpers for the harness: input, windows of a child process, the clipboard (and
//! putting it back), process figures, the refresh interval and the benchmark header.
//!
//! Window classes and titles are only read for windows of processes the harness started.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::time::Duration;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, FILETIME, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, POINT, RECT,
    SYSTEMTIME, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWM_TIMING_INFO, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetCompositionTimingInfo,
    DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardOwner,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows::Win32::System::Threading::{
    AttachThreadInput, GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetCurrentThreadId,
    GetGuiResources, GetPriorityClass, GetProcessAffinityMask, GetProcessHandleCount,
    GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, PROCESS_VM_READ, QueryFullProcessImageNameW,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_LBUTTON, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MENU, VK_RBUTTON, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_SNAPSHOT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, EnumChildWindows, EnumWindows, GA_ROOT, GUI_INMENUMODE,
    GUITHREADINFO, GW_OWNER, GetAncestor, GetClassNameW, GetClientRect, GetCursorPos, GetDlgCtrlID,
    GetForegroundWindow, GetGUIThreadInfo, GetParent, GetSystemMetrics, GetWindow,
    GetWindowDisplayAffinity, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
    HWND_MESSAGE, HWND_TOPMOST, IsWindowVisible, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW, SetCursorPos, SetForegroundWindow,
    SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_GETTEXT, WM_NULL,
    WM_SETTEXT, WindowFromPoint,
};
use windows::core::{BOOL, PWSTR, w};

use crate::soak::Sample;

/// The QueryPerformanceCounter clock, which DXGI frame times also use.
#[derive(Debug, Clone, Copy)]
pub struct Qpc {
    freq: i64,
}

impl Qpc {
    /// The clock.
    pub fn new() -> Qpc {
        let mut freq = 0i64;
        // SAFETY: `freq` is a live local.
        let _ = unsafe { QueryPerformanceFrequency(&mut freq) };
        Qpc { freq: freq.max(1) }
    }

    /// Now, in counts.
    pub fn now(&self) -> i64 {
        let mut t = 0i64;
        // SAFETY: `t` is a live local.
        let _ = unsafe { QueryPerformanceCounter(&mut t) };
        t
    }

    /// Milliseconds from `a` to `b`.
    pub fn ms(&self, a: i64, b: i64) -> f64 {
        (b - a) as f64 * 1000.0 / self.freq as f64
    }

    /// `ms` milliseconds in counts.
    pub fn ticks(&self, ms: f64) -> i64 {
        (ms * self.freq as f64 / 1000.0).round() as i64
    }
}

impl Default for Qpc {
    fn default() -> Self {
        Qpc::new()
    }
}

fn key(vk: u16, up: bool) -> INPUT {
    let mut flags = if up {
        KEYEVENTF_KEYUP
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    if vk == VK_LWIN.0 || vk == VK_SNAPSHOT.0 || vk == VK_RMENU.0 || vk == VK_RCONTROL.0 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send(inputs: &[INPUT]) -> bool {
    // SAFETY: `inputs` is a live slice of complete INPUTs of the stated size.
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    sent as usize == inputs.len()
}

/// Presses Win+Shift+S. Returns the clock just before the S key goes down, or `None` when
/// Windows refused the input (another desktop has it).
pub fn press_win_shift_s(clock: &Qpc) -> Option<i64> {
    press_win_shift(clock, b'S')
}

/// Presses Win+Shift+T, the Text extractor's key; as [`press_win_shift_s`].
pub fn press_win_shift_t(clock: &Qpc) -> Option<i64> {
    press_win_shift(clock, b'T')
}

/// Presses Win+Shift+C, the colour picker's key; as [`press_win_shift_s`].
pub fn press_win_shift_c(clock: &Qpc) -> Option<i64> {
    press_win_shift(clock, b'C')
}

/// Turns the mouse wheel by `notches` (positive away from the user) with Ctrl held, one
/// notch per input, as a notched wheel sends them. Returns when every input was taken.
pub fn ctrl_wheel(notches: i32) -> bool {
    wheel_with(notches, Some(VK_LCONTROL))
}

/// As [`ctrl_wheel`], with Shift held instead.
pub fn shift_wheel(notches: i32) -> bool {
    wheel_with(notches, Some(VK_LSHIFT))
}

/// As [`ctrl_wheel`], without a modifier.
pub fn wheel(notches: i32) -> bool {
    wheel_with(notches, None)
}

fn wheel_with(notches: i32, modifier: Option<VIRTUAL_KEY>) -> bool {
    let step = if notches < 0 { -120 } else { 120 };
    let mut inputs = Vec::with_capacity(notches.unsigned_abs() as usize + 2);
    if let Some(vk) = modifier {
        inputs.push(key(vk.0, false));
    }
    inputs.extend((0..notches.unsigned_abs()).map(|_| wheel_notch(step)));
    if let Some(vk) = modifier {
        inputs.push(key(vk.0, true));
    }
    send(&inputs)
}

/// One notch towards a larger zone.
pub fn wheel_up() -> bool {
    send(&[wheel_notch(120)])
}

fn wheel_notch(delta: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                // A signed amount carried in the unsigned field, as Windows defines it.
                mouseData: delta as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Presses Win+Shift+R, the recording key. Only while the test copy takes it (a recording
/// case's settings): otherwise Windows hands it to its own Snipping Tool.
pub fn press_win_shift_r() -> bool {
    press_win_shift(&Qpc::new(), b'R').is_some()
}

/// How long Win+Shift are held before the letter by default: the 5 ms every benchmark
/// before 2026-12-11 used, so old numbers stay comparable. Real presses hold them far
/// longer (p10 79 ms, p50 164 ms in the user's logs of 2026-12-05 to 12-11).
pub const DEFAULT_PREFIX_LEAD: Duration = Duration::from_millis(5);

/// Presses Win+Shift and the letter `letter` (upper case, its virtual-key code).
fn press_win_shift(clock: &Qpc, letter: u8) -> Option<i64> {
    press_win_shift_with(clock, letter, DEFAULT_PREFIX_LEAD, || true)
}

/// [`press_win_shift_s`] holding Win+Shift `lead` before the S, and calling `before_letter`
/// once that time is up, right before the S goes down.
pub fn press_win_shift_s_with(
    clock: &Qpc,
    lead: Duration,
    before_letter: impl FnOnce(),
) -> Option<i64> {
    press_win_shift_with(clock, b'S', lead, || {
        before_letter();
        true
    })
}

/// Check the trigger condition after the prefix delay. On refusal release
/// the modifiers without sending the letter.
pub fn press_win_shift_with(
    clock: &Qpc,
    letter: u8,
    lead: Duration,
    before_letter: impl FnOnce() -> bool,
) -> Option<i64> {
    let s = u16::from(letter);
    let held = send(&[key(VK_LWIN.0, false), key(VK_LSHIFT.0, false)]);
    finish_shortcut(
        || {
            if !held {
                return false;
            }
            std::thread::sleep(lead);
            before_letter()
        },
        || {
            let t0 = clock.now();
            let ok = send(&[key(s, false), key(s, true)]);
            std::thread::sleep(Duration::from_millis(5));
            ok.then_some(t0)
        },
        || send(&[key(VK_LSHIFT.0, true), key(VK_LWIN.0, true)]),
    )
}

fn finish_shortcut(
    ready: impl FnOnce() -> bool,
    letter: impl FnOnce() -> Option<i64>,
    release: impl FnOnce() -> bool,
) -> Option<i64> {
    let at = ready().then(letter).flatten();
    if release() { at } else { None }
}

/// Presses and releases one key.
pub fn press_key(vk: u16) -> bool {
    send(&[key(vk, false), key(vk, true)])
}

/// Types `text` as Unicode characters (`KEYEVENTF_UNICODE`), independent of CapsLock or
/// keyboard layout.
pub fn type_text(text: &str) -> bool {
    let mut inputs = Vec::new();
    for unit in text.encode_utf16() {
        for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: unit,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
    }
    inputs.is_empty() || send(&inputs)
}

/// One half of a Ctrl hold, for pointer movement between the two key presses.
pub fn ctrl(down: bool) -> bool {
    send(&[key(VK_LCONTROL.0, !down)])
}

/// Whether Left Ctrl is currently down according to Windows' input thread.
pub fn ctrl_held() -> bool {
    // SAFETY: plain call.
    unsafe { GetAsyncKeyState(i32::from(VK_LCONTROL.0)) < 0 }
}

/// One half of a Shift hold (for Shift+click on Copy).
pub fn shift(down: bool) -> bool {
    send(&[key(VK_LSHIFT.0, !down)])
}

/// One half of a Left or Right Alt hold.
pub fn alt(right: bool, down: bool) -> bool {
    let vk = if right { VK_RMENU.0 } else { VK_LMENU.0 };
    send(&[key(vk, !down)])
}

/// Whether either Alt key is currently down according to Windows' input thread.
pub fn alt_held() -> bool {
    // SAFETY: plain call.
    unsafe { GetAsyncKeyState(i32::from(VK_MENU.0)) < 0 }
}

/// Presses `vk` with Ctrl held (Ctrl+C, Ctrl+Z).
pub fn press_ctrl(vk: u16) -> bool {
    send(&[
        key(VK_LCONTROL.0, false),
        key(vk, false),
        key(vk, true),
        key(VK_LCONTROL.0, true),
    ])
}

/// Presses `vk` with Ctrl+Shift held (Ctrl+Shift+C).
pub fn press_ctrl_shift(vk: u16) -> bool {
    send(&[
        key(VK_LCONTROL.0, false),
        key(VK_LSHIFT.0, false),
        key(vk, false),
        key(vk, true),
        key(VK_LSHIFT.0, true),
        key(VK_LCONTROL.0, true),
    ])
}

/// Presses `vk` with Ctrl+Shift held, returning the QPC timestamp right before `vk` goes down.
/// Releases Shift and Ctrl in the same `SendInput` batch with no trailing sleep so callers
/// timing clipboard arrival can begin polling immediately.
pub fn press_ctrl_shift_timed(clock: &Qpc, vk: u16) -> Option<i64> {
    if !send(&[key(VK_LCONTROL.0, false), key(VK_LSHIFT.0, false)]) {
        let _ = send(&[key(VK_LSHIFT.0, true), key(VK_LCONTROL.0, true)]);
        return None;
    }
    std::thread::sleep(DEFAULT_PREFIX_LEAD);
    let t0 = clock.now();
    let ok = send(&[
        key(vk, false),
        key(vk, true),
        key(VK_LSHIFT.0, true),
        key(VK_LCONTROL.0, true),
    ]);
    if !ok {
        let _ = send(&[key(VK_LSHIFT.0, true), key(VK_LCONTROL.0, true)]);
        return None;
    }
    Some(t0)
}

/// On AltGr layouts Windows adds Left Ctrl to Right Alt. Release only the
/// Ctrl that appeared with our press, then verify the isolated Right Alt.
fn begin_alt(right: bool) -> Option<u16> {
    let vk = if right { VK_RMENU.0 } else { VK_LMENU.0 };
    // SAFETY: plain queries for the test modifiers.
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(vk.0)) < 0 };
    if right && (down(VK_LCONTROL) || down(VK_RCONTROL)) {
        return None;
    }
    if !alt(right, true) {
        let _ = alt(right, false);
        return None;
    }
    std::thread::sleep(DEFAULT_PREFIX_LEAD);
    if right {
        let limit = Duration::from_secs(1);
        if !wait_for(limit, || down(VK_RMENU))
            || (down(VK_LCONTROL) && !ctrl(false))
            || !wait_for(limit, || {
                down(VK_RMENU) && !down(VK_LMENU) && !down(VK_LCONTROL) && !down(VK_RCONTROL)
            })
        {
            let _ = alt(true, false);
            return None;
        }
    }
    Some(vk)
}

/// Presses Left or Right Alt + PrtScn, returning the QPC timestamp right before PrtScn goes
/// down. Releases Alt in the same `SendInput` batch with no trailing sleep so callers timing
/// clipboard arrival can begin polling immediately.
pub fn press_alt_print_screen(right_alt: bool, clock: &Qpc) -> Option<i64> {
    let alt_vk = begin_alt(right_alt)?;
    let t0 = clock.now();
    let ok = send(&[
        key(VK_SNAPSHOT.0, false),
        key(VK_SNAPSHOT.0, true),
        key(alt_vk, true),
    ]);
    if !ok {
        let _ = send(&[key(alt_vk, true)]);
        return None;
    }
    Some(t0)
}

/// Holds Left or Right Alt, sends one PrtScn key-down followed by `extra_repeats` repeated
/// PrtScn key-downs (simulating a held key's auto-repeat), then releases PrtScn and Alt.
pub fn hold_alt_print_screen_repeat(right_alt: bool, extra_repeats: usize) -> bool {
    let Some(alt_vk) = begin_alt(right_alt) else {
        return false;
    };
    let mut ok = send(&[key(VK_SNAPSHOT.0, false)]);
    for _ in 0..extra_repeats {
        std::thread::sleep(Duration::from_millis(15));
        ok &= send(&[key(VK_SNAPSHOT.0, false)]);
    }
    ok &= send(&[key(VK_SNAPSHOT.0, true)]);
    std::thread::sleep(Duration::from_millis(5));
    let released = send(&[key(alt_vk, true)]);
    ok && released
}

/// Presses plain PrtScn, as the keyboard sends it (an extended key).
pub fn press_print_screen() -> bool {
    press_key(VK_SNAPSHOT.0)
}

/// Presses Enter.
pub fn press_enter() -> bool {
    press_key(VK_RETURN.0)
}

/// Puts the pointer at `x`, `y` (physical pixels, virtual-desktop coordinates). Windows
/// sends the window under it a mouse move.
pub fn move_to(x: i32, y: i32) -> bool {
    // SAFETY: plain call.
    unsafe { SetCursorPos(x, y) }.is_ok()
}

/// The pointer to `(x, y)` as a mouse moves it: one absolute move through Windows' input
/// thread, which wakes the window under the pointer (or the one holding the capture) with
/// a move message, as hardware input does. [`move_to`] only sets the position: the move
/// message comes when that window's thread next looks at its queue for another reason, so
/// a program waiting for input sees the move late (snip's drags, 2026-11-28: 0.7 ms at
/// 1000 moves a second, 2.9 ms at 125, median), and the latency measured is the wait for
/// its next frame, not snip's. Absolute moves skip pointer acceleration; the position
/// arrives a fraction of a millisecond later, in order with the button presses sent after.
pub fn mouse_move_to(x: i32, y: i32) -> bool {
    // SAFETY: plain calls.
    let desk = unsafe {
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ]
    };
    let Some((dx, dy)) = absolute_coords((x, y), desk) else {
        return move_to(x, y);
    };
    send(&[INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }])
}

/// The normalised coordinates (0 to 65535 across the virtual desktop `desk`: left, top,
/// width, height) Windows maps back to exactly pixel `p`: the smallest value whose
/// `value * size / 65536`, rounded down, is `p`'s offset. Checked on screen for every pixel
/// of a 3840 x 2160 desktop (2026-11-28). `None` for an empty desktop or a point outside it.
pub fn absolute_coords(p: (i32, i32), desk: [i32; 4]) -> Option<(i32, i32)> {
    let [left, top, w, h] = desk;
    let one = |v: i32, origin: i32, size: i32| {
        let off = i64::from(v) - i64::from(origin);
        (size > 0 && (0..i64::from(size)).contains(&off))
            .then(|| ((off * 65536 + i64::from(size) - 1) / i64::from(size)) as i32)
    };
    Some((one(p.0, left, w)?, one(p.1, top, h)?))
}

/// One real relative mouse move, then the pointer back exactly where it was. Windows keeps
/// the pointer suppressed after touch or pen input until the mouse itself moves;
/// `SetCursorPos` doesn't count.
///
/// Injected input is handled later, on Windows' input thread: this returns only once the
/// move has been seen (the pointer left its place) and the pointer is back, so the move
/// cannot reach a window that appears afterwards (the overlay), nor leave the pointer a
/// pixel off (pointer acceleration applies to relative moves). False when the move was not
/// seen within 200 ms; the pointer is put back anyway.
pub fn nudge_mouse() -> bool {
    let Some(before) = cursor_pos() else {
        return false;
    };
    // Far enough that acceleration cannot round it to no move at all.
    let dx = if before.0 > 0 { -8 } else { 8 };
    let sent = send(&[INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy: 0,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }]);
    let seen = sent && wait_for(Duration::from_millis(200), || cursor_pos() != Some(before));
    move_to(before.0, before.1);
    seen && cursor_pos() == Some(before)
}

/// Where the pointer is (physical pixels, virtual-desktop coordinates).
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: `p` is a live local.
    unsafe { GetCursorPos(&mut p) }.ok()?;
    Some((p.x, p.y))
}

/// The left button down or up, where the pointer is.
pub fn left_button(down: bool) -> bool {
    let flags: MOUSE_EVENT_FLAGS = if down {
        MOUSEEVENTF_LEFTDOWN
    } else {
        MOUSEEVENTF_LEFTUP
    };
    send(&[INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }])
}

/// The right button down or up, where the pointer is.
pub fn right_button(down: bool) -> bool {
    let flags: MOUSE_EVENT_FLAGS = if down {
        MOUSEEVENTF_RIGHTDOWN
    } else {
        MOUSEEVENTF_RIGHTUP
    };
    send(&[INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }])
}

struct Search {
    pid: u32,
    class: Vec<u16>,
    found: Vec<isize>,
}

unsafe extern "system" fn collect(h: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` is the `Search` that `windows_of` passes, alive for the whole enumeration.
    let search = unsafe { &mut *(lp.0 as *mut Search) };
    let mut pid = 0u32;
    // SAFETY: `pid` is a live local.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == search.pid {
        let mut name = [0u16; 128];
        // SAFETY: the buffer is a live local; its length is passed with it.
        let n = unsafe { GetClassNameW(h, &mut name) };
        let n = usize::try_from(n).unwrap_or(0);
        if name.get(..n) == Some(search.class.as_slice()) {
            search.found.push(h.0 as isize);
        }
    }
    BOOL(1)
}

/// The top-level windows of process `pid` with window class `class`.
pub fn windows_of(pid: u32, class: &str) -> Vec<isize> {
    let mut search = Search {
        pid,
        class: class.encode_utf16().collect(),
        found: Vec::new(),
    };
    // SAFETY: `collect` matches WNDENUMPROC; `search` outlives the call.
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut search as isize)) };
    search.found
}

/// Asks the window `hwnd` of `pattern.exe` (its focus window, in front) to let the process
/// `pid` take the foreground ([`crate::PATTERN_GRANT_FOREGROUND`]). True when it did; the
/// right lasts until the next input not meant for `pid` (`AllowSetForegroundWindow`).
pub fn ask_grant_foreground(hwnd: isize, pid: u32) -> bool {
    ask_window(hwnd, crate::PATTERN_GRANT_FOREGROUND, pid as usize, 0) == 1
}

/// The test overlay's answer, or zero when busy or gone.
pub fn overlay_probe(hwnd: isize, question: usize, arg: isize) -> usize {
    ask_window(hwnd, snip_win::overlay_probe::MESSAGE, question, arg)
}

/// Sends a synchronous command or query to a `pattern.exe` window (`WM_APP + ...`), returning
/// its `LRESULT` or 0 on timeout/failure.
pub fn send_window_cmd(hwnd: isize, msg: u32, wp: usize, lp: isize) -> usize {
    ask_window(hwnd, msg, wp, lp)
}

/// Measures a synchronous `WM_NULL` round-trip to `hwnd` (in milliseconds) without changing
/// its state. Returns `None` when the window is gone or does not answer within `timeout_ms`.
pub fn ping_window(hwnd: isize, timeout_ms: u32, clock: &Qpc) -> Option<f64> {
    let mut result = 0usize;
    let t0 = clock.now();
    // SAFETY: `WM_NULL` carries no pointers; `result` is a live local.
    let ok = unsafe {
        SendMessageTimeoutW(
            HWND(hwnd as *mut _),
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            timeout_ms,
            Some(&raw mut result),
        )
    };
    let t1 = clock.now();
    (ok.0 != 0).then(|| clock.ms(t0, t1))
}

/// The owner window of `hwnd` (`GetWindow(hwnd, GW_OWNER)`), or 0 if none.
pub fn window_owner(hwnd: isize) -> isize {
    // SAFETY: plain read-only query.
    unsafe { GetWindow(HWND(hwnd as *mut _), GW_OWNER) }
        .map(|h| h.0 as isize)
        .unwrap_or(0)
}

/// Read a control in the process under test. GetWindowTextW cannot read another
/// process's edit box, even when it contains a suggested Save as file name.
pub fn window_text_long(hwnd: isize) -> String {
    let mut text = [0u16; 1024];
    let mut n = 0usize;
    // SAFETY: Windows marshals WM_GETTEXT across processes. The writable buffer
    // and result live through the synchronous call. The capacity includes the NUL.
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(hwnd as *mut _),
            WM_GETTEXT,
            WPARAM(text.len()),
            LPARAM(text.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&raw mut n),
        )
    };
    if sent.0 == 0 {
        return String::new();
    }
    String::from_utf16_lossy(text.get(..n).unwrap_or_default())
}

/// Sets the text of a control (`WM_SETTEXT`), waiting up to 2 s. True when accepted.
pub fn set_window_text(hwnd: isize, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let mut result = 0usize;
    // SAFETY: `wide` is NUL-terminated and outlives the synchronous `SendMessageTimeoutW` call.
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(hwnd as *mut _),
            WM_SETTEXT,
            WPARAM(0),
            LPARAM(wide.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&raw mut result),
        )
    };
    sent.0 != 0 && result != 0
}

/// Cancels a modal dialog (`IDCANCEL = 2`) asynchronously so cleanup never hangs.
pub fn cancel_dialog(dlg: isize) {
    // SAFETY: posting a plain `WM_COMMAND` with no pointers.
    let _ = unsafe { PostMessageW(Some(HWND(dlg as *mut _)), WM_COMMAND, WPARAM(2), LPARAM(0)) };
}

struct SaveDialogControls {
    edit: Option<isize>,
    save_btn: Option<isize>,
}

fn class_of(h: HWND) -> String {
    let mut name = [0u16; 128];
    // SAFETY: `name` is a live local; its length is passed with it.
    let n = unsafe { GetClassNameW(h, &mut name) };
    String::from_utf16_lossy(name.get(..usize::try_from(n).unwrap_or(0)).unwrap_or(&[]))
}

unsafe extern "system" fn find_save_controls_proc(h: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` points to `SaveDialogControls` owned by `find_save_dialog_controls`.
    let out = unsafe { &mut *(lp.0 as *mut SaveDialogControls) };
    // SAFETY: plain read-only queries on a child window handle.
    if !unsafe { IsWindowVisible(h) }.as_bool() {
        return BOOL(1);
    }
    let class = class_of(h);
    // SAFETY: plain read-only query.
    let id = unsafe { GetDlgCtrlID(h) };
    if out.edit.is_none() && class.eq_ignore_ascii_case("Edit") && id == 1001 {
        // SAFETY: plain read-only query.
        if let Ok(parent) = unsafe { GetParent(h) }
            && class_of(parent).eq_ignore_ascii_case("ComboBox")
        {
            out.edit = Some(h.0 as isize);
        }
    } else if out.save_btn.is_none() && class.eq_ignore_ascii_case("Button") && id == 1 {
        out.save_btn = Some(h.0 as isize);
    }
    BOOL(1)
}

/// Locates `(file_name_edit_hwnd, save_button_hwnd)` inside a Windows `IFileSaveDialog`
/// (`#32770`) window. The File name box is the visible `Edit` (ID `1001`) inside a `ComboBox`,
/// and the Save button is the visible `Button` with `IDOK` (`1`).
pub fn find_save_dialog_controls(dlg: isize) -> Option<(isize, isize)> {
    let mut out = SaveDialogControls {
        edit: None,
        save_btn: None,
    };
    // SAFETY: `find_save_controls_proc` matches `WNDENUMPROC` and `out` outlives the call.
    let _ = unsafe {
        EnumChildWindows(
            Some(HWND(dlg as *mut _)),
            Some(find_save_controls_proc),
            LPARAM(&raw mut out as isize),
        )
    };
    Some((out.edit?, out.save_btn?))
}

/// Holds the Windows clipboard open on a dedicated thread owned by this harness process until
/// [`ClipboardHold::release`] or drop. Used to verify that Facet's editor keeps answering
/// window messages while the clipboard is momentarily busy.
pub struct ClipboardHold {
    release_tx: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ClipboardHold {
    /// Opens the clipboard on a helper thread and returns once it is held.
    pub fn acquire() -> Result<Self, String> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::Builder::new()
            .name("harness-clip-hold".into())
            .spawn(move || {
                // SAFETY: message-only window of a system class, destroyed before exit.
                let owner = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("STATIC"),
                        None,
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        Some(HWND_MESSAGE),
                        None,
                        None,
                        None,
                    )
                };
                let Ok(owner) = owner else {
                    let _ = ready_tx.send(Err("could not create clipboard hold window".to_owned()));
                    return;
                };
                if !open_clipboard(Some(owner)) {
                    // SAFETY: created above.
                    let _ = unsafe { DestroyWindow(owner) };
                    let _ = ready_tx.send(Err("could not open clipboard to hold it".to_owned()));
                    return;
                }
                let _ = ready_tx.send(Ok(()));
                // Wait for explicit release, with a hard safety ceiling so we never lock the
                // clipboard indefinitely even if the caller stalls.
                let _ = release_rx.recv_timeout(Duration::from_secs(2));
                // SAFETY: opened and created above on this thread.
                unsafe {
                    let _ = CloseClipboard();
                    let _ = DestroyWindow(owner);
                }
            })
            .map_err(|e| format!("spawn clipboard hold thread: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(Self {
                release_tx: Some(release_tx),
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = release_tx.send(());
                let _ = thread.join();
                Err("timed out acquiring clipboard hold".to_owned())
            }
        }
    }

    /// Releases the clipboard and waits for the helper thread to close it.
    pub fn release(mut self) {
        self.finish();
    }

    fn finish(&mut self) {
        if let Some(tx) = self.release_tx.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for ClipboardHold {
    fn drop(&mut self) {
        self.finish();
    }
}

fn ask_window(hwnd: isize, msg: u32, wp: usize, lp: isize) -> usize {
    let mut result = 0usize;
    // SAFETY: a plain call; the result is written to a live local. A vanished window makes
    // it return 0.
    let sent = unsafe {
        SendMessageTimeoutW(
            HWND(hwnd as *mut _),
            msg,
            WPARAM(wp),
            LPARAM(lp),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&raw mut result),
        )
    };
    if sent.0 != 0 { result } else { 0 }
}

/// Whether window `hwnd` is visible.
pub fn is_visible(hwnd: isize) -> bool {
    // SAFETY: a plain query; an invalid handle reads as not visible.
    unsafe { IsWindowVisible(HWND(hwnd as *mut _)) }.as_bool()
}

/// The title of a window of a process the harness started.
pub fn title(hwnd: isize) -> String {
    let mut text = [0u16; 128];
    // SAFETY: the buffer is a live local; its length is passed with it.
    let n = unsafe { GetWindowTextW(HWND(hwnd as *mut _), &mut text) };
    String::from_utf16_lossy(text.get(..usize::try_from(n).unwrap_or(0)).unwrap_or(&[]))
}

/// The window's rectangle on the virtual desktop.
pub fn window_rect(hwnd: isize) -> Option<[i32; 4]> {
    let mut r = RECT::default();
    // SAFETY: `r` is a live local.
    unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r) }.ok()?;
    Some([r.left, r.top, r.right, r.bottom])
}

/// The window's visible frame (`DWMWA_EXTENDED_FRAME_BOUNDS`), excluding invisible resize
/// borders.
pub fn extended_frame_bounds(hwnd: isize) -> Option<[i32; 4]> {
    let mut r = RECT::default();
    // SAFETY: `r` is a live RECT whose size is passed.
    unsafe {
        DwmGetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .ok()?;
    Some([r.left, r.top, r.right, r.bottom])
}

/// The window's display affinity (`GetWindowDisplayAffinity`).
pub fn window_display_affinity(hwnd: isize) -> Option<u32> {
    let mut affinity = 0u32;
    // SAFETY: `affinity` is a live local.
    unsafe { GetWindowDisplayAffinity(HWND(hwnd as *mut _), &mut affinity) }.ok()?;
    Some(affinity)
}

/// Whether `hwnd`'s GUI thread is currently in menu mode (`GUI_INMENUMODE`).
pub fn in_menu_mode(hwnd: isize) -> bool {
    // SAFETY: plain queries; `info` is a live local with its size set.
    unsafe {
        let thread = GetWindowThreadProcessId(HWND(hwnd as *mut _), None);
        if thread == 0 {
            return false;
        }
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(thread, &mut info).is_ok() && (info.flags.0 & GUI_INMENUMODE.0) != 0
    }
}

/// The DPI of a window of a process the harness started: its monitor's for a per-monitor
/// aware window, 96 for one Windows scales; 0 for a handle that is no window.
pub fn dpi_of(hwnd: isize) -> u32 {
    // SAFETY: a plain call; a stale handle gives 0.
    unsafe { GetDpiForWindow(HWND(hwnd as *mut _)) }
}

/// The client area of a window of a process the harness started, on the virtual desktop.
pub fn client_rect(hwnd: isize) -> Option<[i32; 4]> {
    let h = HWND(hwnd as *mut _);
    let mut r = RECT::default();
    // SAFETY: `r` is a live local.
    unsafe { GetClientRect(h, &mut r) }.ok()?;
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: `origin` is a live local.
    if !unsafe { ClientToScreen(h, &mut origin) }.as_bool() {
        return None;
    }
    Some([origin.x, origin.y, origin.x + r.right, origin.y + r.bottom])
}

/// Asks a window of a process the harness started to close, as its close button does.
pub fn close_window(hwnd: isize) -> bool {
    // SAFETY: a posted message with no pointers in it.
    unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// The top-level window under screen point `x`, `y` (0 when none).
pub fn window_at(x: i32, y: i32) -> isize {
    // SAFETY: plain queries; a null handle reads as none.
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        GetAncestor(h, GA_ROOT).0 as isize
    }
}

/// The foreground window (compared with a window of a process the harness started).
pub fn foreground_window() -> isize {
    // SAFETY: plain call.
    unsafe { GetForegroundWindow() }.0 as isize
}

/// A key Windows leaves unassigned (`0xE8`; Facet's own dummy key): its key-up alone is
/// input no program acts on.
const UNASSIGNED_VK: u16 = 0xE8;

/// One try at giving `hwnd`, a window of a process the harness started, the foreground from
/// this process. `SetForegroundWindow` works only for a process Windows lets take it, one
/// of them "the calling process received the last input event" (Microsoft's notes on
/// `SetForegroundWindow`): an injected key-up of [`UNASSIGNED_VK`] goes first, then the
/// call. True when Windows says the window came in front.
pub fn take_foreground_after_input(hwnd: isize) -> bool {
    let _ = send(&[key(UNASSIGNED_VK, true)]);
    // SAFETY: a plain call on a window handle; an invalid one only makes it fail.
    unsafe { SetForegroundWindow(HWND(hwnd as *mut _)) }.as_bool()
}

/// One try at giving `hwnd` the foreground with this thread's input attached to the
/// foreground window's thread (`AttachThreadInput`, which shares the focus and active
/// window state), detached again right after. True when Windows says the window came in
/// front.
pub fn take_foreground_attached(hwnd: isize) -> bool {
    let target = HWND(hwnd as *mut _);
    // SAFETY: plain calls; `msg` is a live local. The peek only makes sure this thread has
    // a message queue, which `AttachThreadInput` needs; it removes nothing.
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let own = GetCurrentThreadId();
        let front = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let attached = front != 0 && front != own && AttachThreadInput(own, front, true).as_bool();
        let taken = SetForegroundWindow(target).as_bool();
        if attached {
            let _ = AttachThreadInput(own, front, false);
        }
        taken
    }
}

/// The window that holds the mouse capture on `hwnd`'s thread, if any; `None` too when the
/// thread is gone. snip's overlay and editor take the capture as they handle a press of
/// the left button and let it go as they handle its release, so this tells from outside
/// when they have taken in both.
pub fn capture_on_thread_of(hwnd: isize) -> Option<isize> {
    // SAFETY: plain queries; `info` is a live local whose size is passed in it.
    unsafe {
        let thread = GetWindowThreadProcessId(HWND(hwnd as *mut _), None);
        if thread == 0 {
            return None;
        }
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        GetGUIThreadInfo(thread, &mut info).ok()?;
        (!info.hwndCapture.is_invalid()).then_some(info.hwndCapture.0 as isize)
    }
}

/// Whether Windows' input thread has the left button down: true once an injected press has
/// been handled there (posted to the window under the pointer), false again after the
/// release.
pub fn left_button_held() -> bool {
    // SAFETY: plain call.
    let state = unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) };
    state < 0
}

/// Whether Windows' input thread has the right button down.
pub fn right_button_held() -> bool {
    // SAFETY: plain call.
    let state = unsafe { GetAsyncKeyState(i32::from(VK_RBUTTON.0)) };
    state < 0
}

/// Puts a window of a process the harness started among the topmost windows, at their top,
/// without activating it.
pub fn make_topmost(hwnd: isize) -> bool {
    // SAFETY: a plain call on a window handle; an invalid one only makes it fail.
    unsafe {
        SetWindowPos(
            HWND(hwnd as *mut _),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    }
    .is_ok()
}

/// Whether any window of `pid` with `class` is visible.
pub fn any_visible(pid: u32, class: &str) -> bool {
    windows_of(pid, class).into_iter().any(is_visible)
}

/// Waits up to `limit` for `done`, checking every 2 ms.
pub fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = std::time::Instant::now() + limit;
    while std::time::Instant::now() < end {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    done()
}

/// Empties the clipboard. False when another program holds it.
pub fn empty_clipboard() -> bool {
    for _ in 0..10 {
        // SAFETY: plain calls; the clipboard is closed again at once.
        unsafe {
            if OpenClipboard(None).is_ok() {
                let emptied = EmptyClipboard().is_ok();
                let _ = CloseClipboard();
                return emptied;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Whether the clipboard can be opened now (no other program holds it open); closed again
/// at once.
pub fn clipboard_can_open() -> bool {
    // SAFETY: plain calls; the clipboard is closed again at once.
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = CloseClipboard();
            return true;
        }
    }
    false
}

/// The clipboard's sequence number.
pub fn clipboard_sequence() -> u32 {
    // SAFETY: plain call.
    unsafe { GetClipboardSequenceNumber() }
}

/// Whether the clipboard holds a bitmap (CF_DIB, which Windows makes from any bitmap form).
pub fn clipboard_has_bitmap() -> bool {
    const CF_DIB: u32 = 8;
    // SAFETY: plain call.
    unsafe { IsClipboardFormatAvailable(CF_DIB) }.is_ok()
}

/// Whether the clipboard holds files (`CF_HDROP`).
pub fn clipboard_has_files() -> bool {
    const CF_HDROP: u32 = 15;
    // SAFETY: plain call.
    unsafe { IsClipboardFormatAvailable(CF_HDROP) }.is_ok()
}

/// Whether the clipboard holds any picture format (`CF_BITMAP`, `CF_DIB`, `CF_DIBV5`, or
/// registered `"PNG"`).
pub fn clipboard_has_any_picture() -> bool {
    const CF_BITMAP: u32 = 2;
    const CF_DIB: u32 = 8;
    const CF_DIBV5: u32 = 17;
    // SAFETY: plain calls; registering an existing format name returns its id.
    unsafe {
        if [CF_BITMAP, CF_DIB, CF_DIBV5]
            .into_iter()
            .any(|f| IsClipboardFormatAvailable(f).is_ok())
        {
            return true;
        }
        let png = RegisterClipboardFormatW(w!("PNG"));
        png != 0 && IsClipboardFormatAvailable(png).is_ok()
    }
}

/// The process id owning the clipboard right now, or `None` when the clipboard has no owner
/// (such as Windows' own Alt+PrtScn bitmap).
pub fn clipboard_owner_pid() -> Option<u32> {
    // SAFETY: plain read-only queries; `pid` is a live local.
    let owner = unsafe { GetClipboardOwner() }.ok()?;
    if owner.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: `pid` is a live local.
    unsafe { GetWindowThreadProcessId(owner, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

/// Whether process `pid` still runs. A process that has ended stays openable, and its
/// figures readable, for as long as any program holds a handle to it, so a successful
/// [`process_figures`] does not tell that it runs; its process object is signalled once it
/// has ended. False when it cannot be opened.
pub fn process_running(pid: u32) -> bool {
    // SAFETY: plain call; the handle is closed below.
    let Ok(h) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
        return false;
    };
    // SAFETY: `h` came from OpenProcess with PROCESS_SYNCHRONIZE; a zero wait only looks.
    let running = unsafe { WaitForSingleObject(h, 0) } == WAIT_TIMEOUT;
    // SAFETY: `h` came from OpenProcess and is not used afterwards.
    let _ = unsafe { CloseHandle(h) };
    running
}

/// A process's private bytes and its CPU time so far (user and kernel), in 100 ns.
pub fn process_figures(pid: u32) -> Option<(u64, u64)> {
    let h = open_for_figures(pid)?;
    let figures = figures_of(h);
    // SAFETY: `h` came from OpenProcess and is not used afterwards.
    let _ = unsafe { CloseHandle(h) };
    figures
}

/// The private bytes of process `pid` now and at their peak over its life
/// (`PagefileUsage` and `PeakPagefileUsage`: the commit charge, private bytes' measure).
pub fn peak_private(pid: u32) -> Option<(u64, u64)> {
    let h = open_for_figures(pid)?;
    let mut mem = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: `mem` is a live PROCESS_MEMORY_COUNTERS_EX whose size is passed; `h` is a
    // valid process handle, closed right after and not used again.
    let ok = unsafe {
        let ok = GetProcessMemoryInfo(h, (&raw mut mem).cast::<PROCESS_MEMORY_COUNTERS>(), mem.cb)
            .is_ok();
        let _ = CloseHandle(h);
        ok
    };
    ok.then_some((mem.PagefileUsage as u64, mem.PeakPagefileUsage as u64))
}

/// A handle to process `pid` that [`figures_of`], `GetProcessHandleCount` and
/// `GetGuiResources` accept; the caller closes it.
fn open_for_figures(pid: u32) -> Option<HANDLE> {
    // SAFETY: plain call; the caller closes the handle.
    unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
    }
    .ok()
}

/// The private bytes and CPU time (100 ns) of the process `h` refers to.
fn figures_of(h: HANDLE) -> Option<(u64, u64)> {
    let mut mem = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: `mem` is a live PROCESS_MEMORY_COUNTERS_EX whose size is passed; the times
    // are live locals; `h` is a valid process handle.
    let ok = unsafe {
        GetProcessMemoryInfo(h, (&raw mut mem).cast::<PROCESS_MEMORY_COUNTERS>(), mem.cb).is_ok()
            && GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok()
    };
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    ok.then(|| (mem.PrivateUsage as u64, t(k) + t(u)))
}

/// The soak's snapshot of process `pid` stamped `minute`: private bytes,
/// open handles, USER and GDI objects, threads and CPU time. `None` when the process cannot
/// be opened or read. `GetGuiResources` gives 0 both for a process without a user
/// interface and when it fails, so the object counts cannot tell those apart.
pub fn sample_process(pid: u32, minute: u32) -> Option<Sample> {
    let h = open_for_figures(pid)?;
    let figures = figures_of(h);
    let mut handles = 0u32;
    // SAFETY: `h` has PROCESS_QUERY_LIMITED_INFORMATION; `handles` is a live local.
    let counted = unsafe { GetProcessHandleCount(h, &mut handles) }.is_ok();
    // SAFETY: `h` refers to a process with PROCESS_QUERY_LIMITED_INFORMATION.
    let user_objects = unsafe { GetGuiResources(h, GR_USEROBJECTS) };
    // SAFETY: as above.
    let gdi_objects = unsafe { GetGuiResources(h, GR_GDIOBJECTS) };
    // SAFETY: `h` came from OpenProcess and is not used afterwards.
    let _ = unsafe { CloseHandle(h) };
    let (private_bytes, cpu_100ns) = figures?;
    let threads = first_process(|e| e.th32ProcessID == pid)?.cntThreads;
    counted.then_some(Sample {
        minute,
        private_bytes,
        handles,
        user_objects,
        gdi_objects,
        threads,
        cpu_ms: cpu_100ns / 10_000,
        cycle: false,
    })
}

/// The app's program file names: today's and the one before the rename to Facet. A copy
/// of either holds the keys and the single instance, so a run waits for neither.
pub const CORE_IMAGES: [&str; 2] = ["facet.exe", "snip.exe"];

/// A running copy of the app ([`CORE_IMAGES`]): its program file name and process id.
pub fn find_core() -> Option<(&'static str, u32)> {
    CORE_IMAGES
        .iter()
        .find_map(|exe| find_process(exe).map(|pid| (*exe, pid)))
}

/// Every running copy of the app ([`CORE_IMAGES`]), with its program file and start time
/// where they can be read.
pub fn core_processes() -> Vec<crate::CoreProcess> {
    let mut found = Vec::new();
    each_process(|entry| {
        let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
        let name = OsString::from_wide(entry.szExeFile.get(..len).unwrap_or(&[]));
        let name = name.to_string_lossy();
        if CORE_IMAGES.iter().any(|exe| name.eq_ignore_ascii_case(exe)) {
            let (path, started) = path_and_start(entry.th32ProcessID);
            found.push(crate::CoreProcess {
                pid: entry.th32ProcessID,
                path,
                started,
            });
        }
    });
    found
}

/// The process of the foreground window and its program file name (not the path); `None`
/// without a foreground window.
pub fn foreground_process() -> Option<(u32, Option<String>)> {
    let mut pid = 0u32;
    // SAFETY: plain calls; `pid` is a live local.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    (pid != 0).then(|| {
        let name = path_and_start(pid).0.and_then(|p| {
            std::path::Path::new(&p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        });
        (pid, name)
    })
}

/// The program file of process `pid` and when it started (UTC); `None` for what cannot be
/// read.
fn path_and_start(pid: u32) -> (Option<String>, Option<String>) {
    // SAFETY: plain call; the handle is closed below.
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return (None, None);
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is a live buffer of `len` characters; `h` is a valid process handle.
    let path = unsafe {
        QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
    }
    .ok()
    .map(|()| String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]));
    let (mut c, mut e, mut k, mut u) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: the times are live locals; `h` is a valid process handle.
    let started = unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) }
        .ok()
        .map(|()| {
            crate::filetime_utc((u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime))
        });
    // SAFETY: `h` came from OpenProcess and is not used afterwards.
    let _ = unsafe { CloseHandle(h) };
    (path, started)
}

/// True for a Core run file or an older daily file (`facet.<date>.log`; `snip.` before the
/// rename to Facet).
pub fn is_core_log(name: &str) -> bool {
    snip_win::run_log::Role::Core.matches(name)
}

/// The id of a running process whose program file is `exe` (such as `SnippingTool.exe`).
pub fn find_process(exe: &str) -> Option<u32> {
    find_process_where(exe, |_| true)
}

/// The id of a running process whose program file is `exe` and whose parent is `parent`:
/// the helper a test copy of the app started, never the user's own.
pub fn find_child_process(parent: u32, exe: &str) -> Option<u32> {
    find_process_where(exe, |p| p == parent)
}

/// The first process whose program file is `exe` and whose parent's id passes `parent`.
fn find_process_where(exe: &str, parent: impl Fn(u32) -> bool) -> Option<u32> {
    first_process(|entry| {
        let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
        let name = OsString::from_wide(entry.szExeFile.get(..len).unwrap_or(&[]));
        name.to_string_lossy().eq_ignore_ascii_case(exe) && parent(entry.th32ParentProcessID)
    })
    .map(|entry| entry.th32ProcessID)
}

/// Calls `f` with the Toolhelp entry of every running process.
fn each_process(mut f: impl FnMut(&PROCESSENTRY32W)) {
    // SAFETY: plain call; the handle is closed below.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `entry` is a live PROCESSENTRY32W with its size set; `snap` is valid.
    let mut more = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
    while more {
        f(&entry);
        // SAFETY: as above.
        more = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
    }
    // SAFETY: `snap` came from CreateToolhelp32Snapshot and is not used afterwards.
    let _ = unsafe { CloseHandle(snap) };
}

/// The Toolhelp entry of the first running process that passes `pick`.
fn first_process(pick: impl Fn(&PROCESSENTRY32W) -> bool) -> Option<PROCESSENTRY32W> {
    // SAFETY: plain call; the handle is closed below.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.ok()?;
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = None;
    // SAFETY: `entry` is a live PROCESSENTRY32W with its size set; `snap` is valid.
    let mut more = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
    while more {
        if pick(&entry) {
            found = Some(entry);
            break;
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
    }
    // SAFETY: `snap` came from CreateToolhelp32Snapshot and is not used afterwards.
    let _ = unsafe { CloseHandle(snap) };
    found
}

/// Ends the process `pid` at once with exit code `code`, as a crash would: no clean-up runs
/// in it. Only for a process the harness's own test copy started.
pub fn end_process(pid: u32, code: u32) -> bool {
    // SAFETY: plain call; the handle is closed below.
    let Ok(h) = (unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }) else {
        return false;
    };
    // SAFETY: `h` came from OpenProcess with PROCESS_TERMINATE.
    let ended = unsafe { TerminateProcess(h, code) }.is_ok();
    // SAFETY: `h` came from OpenProcess and is not used afterwards.
    let _ = unsafe { CloseHandle(h) };
    ended
}

/// What [`on_console_break`] runs.
static ON_BREAK: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// Runs `f` when the console this process shares gets Ctrl+C, Ctrl+Break or is closed (or
/// the user signs out), on the thread Windows starts for it; afterwards the default handler
/// ends this process. Set once: false when already set or refused.
pub fn on_console_break(f: impl Fn() + Send + Sync + 'static) -> bool {
    if ON_BREAK.set(Box::new(f)).is_err() {
        return false;
    }
    // SAFETY: `run_on_break` is a valid handler for the life of the process.
    unsafe { SetConsoleCtrlHandler(Some(run_on_break), true) }.is_ok()
}

unsafe extern "system" fn run_on_break(_ctrl: u32) -> BOOL {
    if let Some(f) = ON_BREAK.get() {
        f();
    }
    // Not handled: the next handler, the default one, ends the process.
    BOOL(0)
}

/// Lets this process outlive the console's Ctrl+C and Ctrl+Break, and holds on as long as
/// Windows allows when the console closes: the test pattern stays until the harness has
/// ended the recording and ends it.
pub fn ignore_console_breaks() -> bool {
    // SAFETY: `outlive_break` is a valid handler for the life of the process.
    unsafe { SetConsoleCtrlHandler(Some(outlive_break), true) }.is_ok()
}

unsafe extern "system" fn outlive_break(ctrl: u32) -> BOOL {
    if ctrl != CTRL_C_EVENT && ctrl != CTRL_BREAK_EVENT {
        // Closed console, sign-out, shutdown: Windows ends the process once this returns,
        // or after its own time-out; wait it out.
        std::thread::sleep(Duration::from_secs(30));
    }
    BOOL(1)
}

/// [`end_process`], then waits up to `limit` until the process has ended (its handle
/// signalled): true once it is gone. Only for a process the harness's own test copy started.
pub fn end_process_and_wait(pid: u32, code: u32, limit: Duration) -> bool {
    // SAFETY: plain call; the handle is closed below.
    let Ok(h) = (unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) })
    else {
        return false;
    };
    // SAFETY: `h` came from OpenProcess with PROCESS_TERMINATE and PROCESS_SYNCHRONIZE.
    let gone = unsafe {
        // A process already ending refuses the call but still signals.
        let _ = TerminateProcess(h, code);
        let ms = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX);
        WaitForSingleObject(h, ms) == WAIT_OBJECT_0
    };
    // SAFETY: `h` came from OpenProcess and is not used afterwards.
    let _ = unsafe { CloseHandle(h) };
    gone
}

/// This process's priority class, process affinity mask and system affinity mask.
pub fn own_priority() -> (u32, usize, usize) {
    // SAFETY: plain calls on this process's pseudo handle; the masks are live locals.
    unsafe {
        let p = GetCurrentProcess();
        let (mut pm, mut sm) = (0usize, 0usize);
        let _ = GetProcessAffinityMask(p, &mut pm, &mut sm);
        (GetPriorityClass(p), pm, sm)
    }
}

/// The benchmark header line for this process (see [`crate::header_from`]).
pub fn header() -> String {
    let (class, pm, sm) = own_priority();
    crate::header_from(class, pm, sm, &windows_build(), &utc_now_iso())
}

/// `CurrentBuildNumber.UBR`, such as `26300.1234`, or `unknown`.
pub fn windows_build() -> String {
    let key = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let mut text = [0u16; 32];
    let mut size = size_of_val(&text) as u32;
    // SAFETY: the buffer and its size in bytes match; the names are static.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS {
        return "unknown".to_owned();
    }
    let len = text.iter().position(|&c| c == 0).unwrap_or(0);
    let build = String::from_utf16_lossy(text.get(..len).unwrap_or(&[]));
    let mut ubr = 0u32;
    let mut size = 4u32;
    // SAFETY: a DWORD buffer of 4 bytes; the names are static.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            w!("UBR"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut ubr).cast()),
            Some(&mut size),
        )
    };
    if status == ERROR_SUCCESS {
        format!("{build}.{ubr}")
    } else {
        build
    }
}

/// The current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_now_iso() -> String {
    // SAFETY: plain call.
    let t: SYSTEMTIME = unsafe { GetSystemTime() };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// The local time now as year, month, day, hour and minute.
pub fn local_minute() -> (u16, u16, u16, u16, u16) {
    // SAFETY: plain call.
    let t: SYSTEMTIME = unsafe { GetLocalTime() };
    (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
}

/// The display's refresh interval in ms, as the compositor reports it
/// (`DwmGetCompositionTimingInfo`); `None` when it cannot say.
pub fn refresh_ms(clock: &Qpc) -> Option<f64> {
    let mut info = DWM_TIMING_INFO {
        cbSize: size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a live DWM_TIMING_INFO with its size set; no window: the
    // compositor's own timing.
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.ok()?;
    let period = { info.qpcRefreshPeriod };
    let ms = clock.ms(0, i64::try_from(period).ok()?);
    (ms > 0.5 && ms < 100.0).then_some(ms)
}

/// Seconds since 1970 by the system clock (UTC), as snip's log stamps its lines.
pub fn wall_clock() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Waits until the clock reads `t`: sleeping while more than 2 ms are left, then spinning,
/// so moves can be sent once per millisecond.
pub fn wait_until(clock: &Qpc, t: i64) {
    loop {
        let left = clock.ms(clock.now(), t);
        if left <= 0.0 {
            return;
        }
        if left > 2.0 {
            std::thread::sleep(Duration::from_millis(1));
        } else {
            std::hint::spin_loop();
        }
    }
}

/// What the clipboard held, to put back afterwards: each format whose data is plain
/// memory, with its bytes. Formats held as GDI objects or private handles are left out.
#[derive(Debug, Default)]
pub struct ClipboardBackup {
    items: Vec<(u32, Vec<u8>)>,
    /// How many formats could not be kept.
    pub skipped: usize,
}

/// Clipboard formats whose data is not a memory block (bitmaps, palettes, metafiles,
/// owner-drawn and private formats).
fn is_handle_format(format: u32) -> bool {
    matches!(
        format,
        2 | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E | 0x200..=0x3FF
    )
}

/// The most a backup keeps, in bytes; a bigger clipboard is not saved.
const BACKUP_LIMIT: usize = 256 << 20;

/// Opens the clipboard for `owner`, retrying while another program holds it.
fn open_clipboard(owner: Option<HWND>) -> bool {
    for _ in 0..25 {
        // SAFETY: plain call; the caller closes the clipboard again.
        if unsafe { OpenClipboard(owner) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Copies what the clipboard holds now. `None` when it cannot be opened or holds more
/// than 256 MB.
pub fn backup_clipboard() -> Option<ClipboardBackup> {
    if !open_clipboard(None) {
        return None;
    }
    let mut backup = ClipboardBackup::default();
    let mut total = 0usize;
    let mut format = 0u32;
    let mut too_big = false;
    loop {
        // SAFETY: the clipboard is open.
        format = unsafe { EnumClipboardFormats(format) };
        if format == 0 {
            break;
        }
        if is_handle_format(format) {
            backup.skipped += 1;
            continue;
        }
        // SAFETY: the clipboard is open; the handle of a memory format is an HGLOBAL,
        // locked only for the copy, and stays the clipboard's.
        let bytes = unsafe {
            GetClipboardData(format).ok().and_then(|h| {
                let mem = HGLOBAL(h.0);
                let size = GlobalSize(mem);
                let p = GlobalLock(mem);
                if p.is_null() {
                    return None;
                }
                let v = std::slice::from_raw_parts(p.cast::<u8>(), size).to_vec();
                let _ = GlobalUnlock(mem);
                Some(v)
            })
        };
        match bytes {
            Some(v) => {
                total += v.len();
                if total > BACKUP_LIMIT {
                    too_big = true;
                    break;
                }
                backup.items.push((format, v));
            }
            None => backup.skipped += 1,
        }
    }
    // SAFETY: opened above.
    let _ = unsafe { CloseClipboard() };
    (!too_big).then_some(backup)
}

/// Puts `backup` back on the clipboard, replacing what is there. False when the
/// clipboard could not be opened or a format was refused.
pub fn restore_clipboard(backup: &ClipboardBackup) -> bool {
    // An owner window is needed: with none, SetClipboardData fails after EmptyClipboard.
    // SAFETY: a message-only window of a system class, destroyed below.
    let owner = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    };
    let Ok(owner) = owner else {
        return false;
    };
    let mut ok = open_clipboard(Some(owner));
    if ok {
        // SAFETY: the clipboard is open by `owner`. Each block is allocated, filled and
        // handed to the clipboard, which owns it from then on; a refused one is freed.
        unsafe {
            ok = EmptyClipboard().is_ok();
            for (format, bytes) in &backup.items {
                let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) else {
                    ok = false;
                    continue;
                };
                let p = GlobalLock(mem);
                if p.is_null() {
                    let _ = GlobalFree(Some(mem));
                    ok = false;
                    continue;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast::<u8>(), bytes.len());
                let _ = GlobalUnlock(mem);
                if SetClipboardData(*format, Some(HANDLE(mem.0))).is_err() {
                    let _ = GlobalFree(Some(mem));
                    ok = false;
                }
            }
            let _ = CloseClipboard();
        }
    }
    // SAFETY: our own window, made above.
    let _ = unsafe { DestroyWindow(owner) };
    ok
}

#[cfg(test)]
mod tests {
    #[test]
    fn bench_refusal_skips_the_letter_but_releases_the_modifiers() {
        for ready in [false, true] {
            let mut sent = false;
            let mut released = false;
            let at = super::finish_shortcut(
                || ready,
                || {
                    sent = true;
                    Some(10)
                },
                || {
                    released = true;
                    true
                },
            );
            assert_eq!((at, sent, released), (ready.then_some(10), ready, true));
        }
    }

    use super::*;

    /// Windows' mapping of a normalised coordinate back to a pixel offset.
    fn pixel(value: i32, size: i32) -> i64 {
        i64::from(value) * i64::from(size) / 65536
    }

    /// A false finding of the soak: facet-ui.exe counted as running after it had
    /// ended, because something still held a handle to it.
    #[test]
    fn an_ended_process_still_referenced_is_not_running() {
        assert!(process_running(std::process::id()));
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/c", "exit"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("cmd.exe starts");
        child.wait().expect("cmd.exe ends");
        // `child` holds its handle until dropped: the ended process is still referenced.
        assert!(!process_running(child.id()));
    }

    #[test]
    fn sampling_this_process_gives_plausible_figures() {
        let s = sample_process(std::process::id(), 7).expect("the test process can be read");
        assert_eq!(s.minute, 7);
        assert!(s.private_bytes > 0, "{s:?}");
        assert!(s.handles > 0, "{s:?}");
        assert!(s.threads > 0, "{s:?}");
    }

    #[test]
    fn absolute_moves_land_on_the_exact_pixel() {
        // Every pixel of one 4K monitor, and of a desktop of two whose left one sits left
        // of the primary (negative coordinates).
        for desk in [[0i32, 0, 3840, 2160], [-1920, -300, 5760, 2460]] {
            let [left, top, w, h] = desk;
            for x in left..left + w {
                let y = top + (x - left).rem_euclid(h);
                let (dx, dy) = absolute_coords((x, y), desk).unwrap_or_else(|| unreachable!());
                assert!(
                    (0..=65535).contains(&dx) && (0..=65535).contains(&dy),
                    "{x},{y}"
                );
                assert_eq!(pixel(dx, w), i64::from(x - left), "x {x} on {desk:?}");
                assert_eq!(pixel(dy, h), i64::from(y - top), "y {y} on {desk:?}");
            }
        }
        // Outside the desktop, or none at all.
        assert_eq!(absolute_coords((3840, 0), [0, 0, 3840, 2160]), None);
        assert_eq!(absolute_coords((-1, 0), [0, 0, 3840, 2160]), None);
        assert_eq!(absolute_coords((0, 0), [0, 0, 0, 0]), None);
    }

    #[test]
    fn handle_formats_are_not_copied_as_memory() {
        // CF_BITMAP, CF_ENHMETAFILE and a GDI object format are handles; CF_UNICODETEXT,
        // CF_DIB and registered formats are memory.
        assert!(is_handle_format(2) && is_handle_format(14) && is_handle_format(0x300));
        assert!(!is_handle_format(13) && !is_handle_format(8) && !is_handle_format(0xC001));
    }

    fn message_only_window(class: windows::core::PCWSTR) -> HWND {
        // SAFETY: a system class, no visible window. The caller destroys it on this thread.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                None,
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("create a message-only window")
    }

    #[test]
    fn reads_a_save_name_from_another_process() {
        const EDIT: &str = "SNIP_E2E_TEST_EDIT";
        const SAMPLE: &str = r"D:\test\saves\écran-桜.png";
        if let Ok(handle) = std::env::var(EDIT) {
            assert!(
                window_text_long(handle.parse().unwrap()) == SAMPLE,
                "wrong file name"
            );
            println!("edit read back");
            return;
        }

        // A same-process test also passes with GetWindowTextW. Let a second
        // instance of this test read the edit, as the harness does for Facet.
        let hwnd = message_only_window(w!("EDIT"));
        let raw = hwnd.0 as isize;
        assert!(set_window_text(raw, SAMPLE));
        let mut reader = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sys::tests::reads_a_save_name_from_another_process",
                "--nocapture",
            ])
            .env(EDIT, raw.to_string())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let finished = wait_for(Duration::from_secs(10), || {
            // SAFETY: the peek dispatches sent messages to our own edit control.
            let _ = unsafe { PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE) };
            reader.try_wait().unwrap().is_some()
        });
        if !finished {
            let _ = reader.kill();
        }
        let out = reader.wait_with_output().unwrap();
        // SAFETY: created above.
        let _ = unsafe { DestroyWindow(hwnd) };
        assert!(finished && out.status.success(), "edit reader failed");
        assert!(String::from_utf8_lossy(&out.stdout).contains("edit read back"));
    }

    #[test]
    fn ping_and_text_helpers_work_on_a_message_only_window() {
        let hwnd = message_only_window(w!("STATIC"));
        let raw = hwnd.0 as isize;
        let clock = Qpc::new();
        let ms = ping_window(raw, 1000, &clock).expect("ping answers on live window");
        assert!((0.0..1000.0).contains(&ms), "ping took {ms} ms");
        assert_eq!(window_owner(raw), 0);
        let sample = r"C:\test\captures\tall-saved.png";
        assert!(set_window_text(raw, sample));
        assert_eq!(window_text_long(raw), sample);
        assert!(find_save_dialog_controls(raw).is_none());
        // SAFETY: created above.
        let _ = unsafe { DestroyWindow(hwnd) };
        assert!(ping_window(raw, 100, &clock).is_none());
    }
}
