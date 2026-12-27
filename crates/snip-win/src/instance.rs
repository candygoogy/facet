//! One running copy per user session. A later launch hands its arguments to the first copy
//! through a hidden message window and `WM_COPYDATA`, then exits.
//!
//! The copy is claimed with a mutex in Facet's private namespace (`snip_names::private`),
//! which no program below this user's Medium integrity and no other account can take
//! first. The first copy also holds the session name older versions used
//! (`Local\snip-instance-<name>`), only as a sign for the installer and for those versions;
//! a copy never takes it as proof that Facet runs. When a copy that is ending still has that
//! name, the new one tries a few more times ([`Sign`]). A message window counts only when its
//! process is this user's, in this session, and one a command may go to
//! (`snip_names::process_takes_commands`): a normal copy also gets the arguments of a launch
//! from an administrator terminal, and a sandboxed program's window of the same class is
//! passed over.

use std::cell::RefCell;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HWND, LPARAM, LRESULT,
    WPARAM,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, DefWindowProcW, FindWindowExW, GetWindowThreadProcessId,
    HWND_MESSAGE, KillTimer, PostMessageW, PostQuitMessage, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    SendMessageTimeoutW, SetTimer, WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_TIMER,
};
use windows::core::PCWSTR;

use crate::system::{create_window, run_message_loop, wide};
use crate::{WinError, lock, process};

/// Marks our `WM_COPYDATA` messages: "SNIP".
const MAGIC: usize = 0x534E_4950;
/// Largest argument block accepted, in bytes.
const MAX_BYTES: u32 = 64 * 1024;
/// How long a later launch looks for the first copy's window, which may still be starting.
const FIND_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a later launch waits for the first copy to take the arguments.
const SEND_TIMEOUT_MS: u32 = 5000;

/// The result of [`single_instance`].
pub enum Launch {
    /// This is the first copy. Keep the guard for as long as the program runs.
    First(InstanceGuard),
    /// Another copy runs and has received the arguments; this one should exit.
    Forwarded,
}

/// Held by the first copy. Dropping it closes the message window and lets a new first copy
/// start.
pub struct InstanceGuard {
    window: isize,
    thread: Option<JoinHandle<()>>,
    slot: Arc<Mutex<Slot>>,
    /// Freed after the message window's thread has ended, and with it the [`Sign`]: the next
    /// copy, which waits for this one, then finds that name free too.
    _mutex: OwnedHandle,
}

/// The session name older versions claim, held as a sign only. It lives on the message
/// window's thread, which tries again on a timer while another copy still has the name.
struct Sign {
    name: Vec<u16>,
    held: Option<OwnedHandle>,
    /// The waits before the tries that are left.
    waits: std::slice::Iter<'static, Duration>,
}

/// The waits before each further try for the [`Sign`]: a copy that is ending frees the name
/// within a moment. After the last one it stays with whatever holds it, and nothing runs.
const SIGN_WAITS: [Duration; 4] = [
    Duration::from_millis(50),
    Duration::from_millis(500),
    Duration::from_secs(3),
    Duration::from_secs(10),
];
/// The message window's timer for the next try.
const SIGN_TIMER: usize = 1;

impl Sign {
    fn new(name: Vec<u16>, held: Option<OwnedHandle>) -> Sign {
        Sign {
            name,
            held,
            waits: SIGN_WAITS.iter(),
        }
    }

    /// The wait before the next try; `None` once the name is held or the tries are used up.
    fn next_wait(&mut self) -> Option<Duration> {
        if self.held.is_some() {
            return None;
        }
        self.waits.next().copied()
    }

    fn try_again(&mut self) {
        if self.held.is_none() {
            self.held = try_claim_mutex(&self.name).ok().flatten();
        }
    }
}

/// Sets the timer of the next try for this thread's [`Sign`], if one is due.
fn schedule_sign(hwnd: HWND) {
    let wait = SIGN.with_borrow_mut(|s| s.as_mut().and_then(Sign::next_wait));
    if let Some(wait) = wait {
        // SAFETY: this thread's own window; no callback, so WM_TIMER comes to its procedure.
        // If it fails, the name is only not tried again.
        unsafe { SetTimer(Some(hwnd), SIGN_TIMER, wait.as_millis() as u32, None) };
    }
}

/// Arguments that arrived, and who gets them.
#[derive(Default)]
struct Slot {
    handler: Option<Box<dyn Fn(Vec<String>) + Send>>,
    /// Arguments that arrived before [`InstanceGuard::on_args`] was called.
    queued: Vec<Vec<String>>,
}

thread_local! {
    /// The slot of the message window that lives on this thread.
    static SLOT: RefCell<Option<Arc<Mutex<Slot>>>> = const { RefCell::new(None) };
    /// The session name of the message window that lives on this thread; `None` when that name
    /// is the claim itself.
    static SIGN: RefCell<Option<Sign>> = const { RefCell::new(None) };
}

/// Claims the instance `name` for this user session, or, if another copy holds it, sends it
/// `args` and returns [`Launch::Forwarded`].
///
/// Retries claiming the mutex while waiting for the running copy's message window so a launch
/// that races an exiting copy promotes cleanly to [`Launch::First`] instead of failing once
/// the old window closes.
pub fn single_instance(name: &str, args: &[String]) -> Result<Launch, WinError> {
    let names = Names::of(name);
    let data = encode(args);
    let size = u32::try_from(data.len())
        .ok()
        .filter(|n| *n <= MAX_BYTES)
        .ok_or(WinError::failed("single instance: arguments too long"))?;
    let deadline = Instant::now() + FIND_TIMEOUT;
    loop {
        if let Some(mutex) = try_claim_mutex(names.claim())? {
            return names
                .start(mutex, |hwnd| send_to_window(hwnd, &data, size).is_ok())
                .map(|guard| guard.map_or(Launch::Forwarded, Launch::First));
        }
        if let Some(hwnd) = instance_window(&names.class) {
            match send_to_window(hwnd, &data, size) {
                Ok(()) => return Ok(Launch::Forwarded),
                Err(e) if Instant::now() >= deadline => return Err(e),
                Err(_) => {
                    // The running copy may have closed its window right as we sent; retry
                    // claiming the mutex or finding its successor until `deadline`.
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(WinError::failed(
                "single instance: timed out waiting for the running copy",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Claims the instance once, without sending anything to another copy's window.
/// On `Ok(None)` the caller can retry its request over the pipe.
pub fn try_claim_instance(name: &str) -> Result<Option<InstanceGuard>, WinError> {
    let names = Names::of(name);
    let Some(mutex) = try_claim_mutex(names.claim())? else {
        return Ok(None);
    };
    names.start(mutex, |_| true)
}

/// The names of one instance.
struct Names {
    /// The mutex in the private namespace; `None` when it cannot be made (then `legacy`
    /// is the claim, as before).
    private: Option<Vec<u16>>,
    /// The session name: `Local\snip-instance-<name>`.
    legacy: Vec<u16>,
    /// The message window's class and title.
    class: Vec<u16>,
}

impl Names {
    fn of(name: &str) -> Names {
        Self::with_namespace(name, snip_names::private)
    }

    fn with_namespace(name: &str, private: impl FnOnce(&str) -> Option<String>) -> Names {
        const LOCAL: &str = "Local\\";
        let label = if name.contains('\\') {
            format!("snip-instance-{}", safe_name(name))
        } else {
            format!("snip-instance-{name}")
        };
        let private = private(&label).map(|n| wide(&n));
        // Both buffers can live for the lifetime of the instance thread. Size them
        // exactly and use the same NUL-terminated class for the session name.
        let mut class = Vec::with_capacity(label.encode_utf16().count() + 1);
        class.extend(label.encode_utf16());
        class.push(0);
        let mut legacy = Vec::with_capacity(LOCAL.len() + class.len());
        legacy.extend(LOCAL.encode_utf16());
        legacy.extend_from_slice(&class);
        Names {
            private,
            legacy,
            class,
        }
    }

    /// The name whose owner is the first copy.
    fn claim(&self) -> &[u16] {
        self.private.as_deref().unwrap_or(&self.legacy)
    }

    /// With the private name claimed, an older copy can still hold the session name.
    /// Yield to its window if the caller accepts it. Ignore other holders as usual.
    fn start(
        self,
        mutex: OwnedHandle,
        yield_to_legacy: impl FnOnce(HWND) -> bool,
    ) -> Result<Option<InstanceGuard>, WinError> {
        let sign = if self.private.is_some() {
            let held = try_claim_mutex(&self.legacy).ok().flatten();
            if held.is_none() && instance_window(&self.class).is_some_and(yield_to_legacy) {
                return Ok(None);
            }
            Some(Sign::new(self.legacy, held))
        } else {
            None
        };
        InstanceGuard::start(self.class, mutex, sign).map(Some)
    }

    /// Whether a new instance can claim this name. A legacy instance also
    /// needs a message window we can hand a command to.
    fn free(&self) -> bool {
        mutex_free(self.claim())
            && (self.private.is_none()
                || mutex_free(&self.legacy)
                || instance_window(&self.class).is_none())
    }
}

/// Attempts to create and own the named instance mutex. Returns `Ok(Some(mutex))` if this
/// call created it, or `Ok(None)` if another copy already holds it.
fn try_claim_mutex(mutex_name: &[u16]) -> Result<Option<OwnedHandle>, WinError> {
    // SAFETY: `mutex_name` is NUL-terminated and outlives the call.
    let handle = unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())) }
        .map_err(|e| WinError::from_win("CreateMutexW", &e))?;
    // SAFETY: no call between CreateMutexW and this read changes the thread's last error.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // SAFETY: `handle` is a valid handle that nothing else owns.
    let mutex = unsafe { OwnedHandle::from_raw_handle(handle.0) };
    if existed {
        drop(mutex);
        return Ok(None);
    }
    Ok(Some(mutex))
}

/// Hands `args` to the copy that holds the instance `name`, as a later launch of it would,
/// without starting a process: `Ok(true)` once that copy took them, `Ok(false)` when no
/// copy runs, or one runs whose window is not there yet (it is still starting or already
/// ending: a launch of the program waits for it, or becomes the next first copy). An error
/// when a copy was found but did not take them.
pub fn forward_to_running(name: &str, args: &[String]) -> Result<bool, WinError> {
    let class = {
        let names = Names::of(name);
        if names.free() {
            return Ok(false);
        }
        names.class
    };
    if instance_window(&class).is_none() {
        return Ok(false);
    }
    forward(&class, args, Duration::ZERO).map(|()| true)
}

/// How many message windows of one class are looked at before giving up.
const MAX_WINDOWS: usize = 64;

/// The message window of the copy that holds the instance of class `class`, if it is there:
/// the first of that class whose process may be handed a command
/// (`snip_names::process_takes_commands`). Others are passed over. For handing on, waiting
/// for that copy only: nothing it says is taken in.
fn instance_window(class: &[u16]) -> Option<HWND> {
    let mut after = None;
    for _ in 0..MAX_WINDOWS {
        // SAFETY: `class` is NUL-terminated and outlives the call.
        let hwnd = unsafe {
            FindWindowExW(
                Some(HWND_MESSAGE),
                after,
                PCWSTR(class.as_ptr()),
                PCWSTR(class.as_ptr()),
            )
        }
        .ok()?;
        let mut pid = 0u32;
        // SAFETY: `pid` is a live local; a window gone meanwhile leaves it 0.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if snip_names::process_takes_commands(pid) {
            return Some(hwnd);
        }
        tracing::warn!(
            pid,
            "single instance: a window of another program passed over"
        );
        after = Some(hwnd);
    }
    None
}

/// `name` with no backslash, which a kernel object name may not hold past its namespace.
fn safe_name(name: &str) -> String {
    name.chars()
        .map(|c| if c == '\\' { '_' } else { c })
        .collect()
}

/// How often [`wait_for_instance_free`] looks again.
const FREE_POLL: Duration = Duration::from_millis(20);

/// Waits up to `timeout` until no copy holds the instance `name`; true once none does.
///
/// A copy restarted after a crash calls it before [`single_instance`]: the copy that
/// crashed started it and is ending, but may not have ended yet, and its arguments would
/// otherwise go to that copy.
///
/// With the private name, the session name counts only while a copy of this user's holds
/// its window (an older version's copy, which claims only that name).
pub fn wait_for_instance_free(name: &str, timeout: Duration) -> bool {
    let names = Names::of(name);
    let end = Instant::now() + timeout;
    loop {
        if names.free() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(FREE_POLL);
    }
}

/// Whether no mutex of the name `mutex_name` exists.
fn mutex_free(mutex_name: &[u16]) -> bool {
    // SAFETY: `mutex_name` is NUL-terminated and outlives the call.
    match unsafe {
        OpenMutexW(
            SYNCHRONIZATION_SYNCHRONIZE,
            false,
            PCWSTR(mutex_name.as_ptr()),
        )
    } {
        Ok(h) => {
            // SAFETY: `h` was just opened and is not used afterwards.
            let _ = unsafe { CloseHandle(h) };
            false
        }
        Err(e) => e.code() == ERROR_FILE_NOT_FOUND.to_hresult(),
    }
}

/// How long to allow for Windows to release the mutex of an exiting process.
const EXIT_SETTLE: Duration = Duration::from_secs(2);

/// Waits for the copy asked to quit through the pipe or the command line.
/// A timeout or refusal leaves that copy running and returns false.
///
/// Only wait for a process with one of the names in `images` (`facet.exe`, and
/// `snip.exe` for the copy installed under the working name).
pub fn end_instance(name: &str, images: &[&str], wait: Duration) -> bool {
    let class = Names::of(name).class;
    let end = Instant::now() + wait;
    loop {
        if wait_for_instance_free(name, Duration::ZERO) {
            return true;
        }
        if let Some(copy) = instance_process(&class) {
            let left = end.saturating_duration_since(Instant::now());
            match process::image_is_one_of(&copy, images) {
                Some(true) => {}
                Some(false) => return false,
                // Windows stops reporting the image as a process exits.
                None => return wait_for_instance_free(name, left.max(EXIT_SETTLE)),
            }
            return process::exited_within(&copy, left)
                && wait_for_instance_free(name, EXIT_SETTLE);
        }
        // Held, but its window is not there (yet): a copy that is starting or ending.
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(FREE_POLL);
    }
}

/// The process that owns the instance window of class `class`, opened only to query
/// and wait for; `None` when there is no such window or it is this process's own.
fn instance_process(class: &[u16]) -> Option<OwnedHandle> {
    let hwnd = instance_window(class)?;
    let mut pid = 0u32;
    // SAFETY: `pid` is a live local; a window gone meanwhile leaves it 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == std::process::id() {
        return None;
    }
    process::open_to_wait(pid)
}

impl InstanceGuard {
    /// Calls `f` with the arguments of every later launch, including any that arrived before
    /// this call. `f` runs on the message window's thread and blocks the later launch until
    /// it returns, so it should only hand the arguments on.
    pub fn on_args(&self, f: impl Fn(Vec<String>) + Send + 'static) {
        let mut slot = lock(&self.slot);
        for args in std::mem::take(&mut slot.queued) {
            f(args);
        }
        slot.handler = Some(Box::new(f));
    }

    fn start(class: Vec<u16>, mutex: OwnedHandle, sign: Option<Sign>) -> Result<Self, WinError> {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let (tx, rx) = mpsc::channel();
        let thread_slot = Arc::clone(&slot);
        let thread = std::thread::Builder::new()
            .name("snip-instance".into())
            .spawn(move || window_thread(&class, thread_slot, sign, &tx))
            .map_err(|_| WinError::failed("single instance: start the window thread"))?;
        match rx.recv() {
            Ok(Ok(window)) => Ok(InstanceGuard {
                window,
                thread: Some(thread),
                slot,
                _mutex: mutex,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(WinError::failed("single instance: the window thread ended"))
            }
        }
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: posting to a window handle is safe even if the window is already gone.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.window as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn window_thread(
    class: &[u16],
    slot: Arc<Mutex<Slot>>,
    sign: Option<Sign>,
    ready: &Sender<Result<isize, WinError>>,
) {
    SLOT.with_borrow_mut(|s| *s = Some(slot));
    SIGN.with_borrow_mut(|s| *s = sign);
    match create_window(class, Some(instance_proc), true) {
        Ok(hwnd) => {
            let _ = ready.send(Ok(hwnd.0 as isize));
            schedule_sign(hwnd);
            run_message_loop();
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
    SIGN.with_borrow_mut(Option::take);
}

unsafe extern "system" fn instance_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => LRESULT(isize::from(receive(lp))),
        WM_TIMER if wp.0 == SIGN_TIMER => {
            // SAFETY: this thread's own window and timer.
            let _ = unsafe { KillTimer(Some(hwnd), SIGN_TIMER) };
            SIGN.with_borrow_mut(|s| s.as_mut().map(Sign::try_again));
            schedule_sign(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: called on the thread that owns the window and its message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: the arguments are the ones Windows passed to this window procedure.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Takes one `WM_COPYDATA`; true when it was ours and was delivered or queued.
fn receive(lp: LPARAM) -> bool {
    if lp.0 == 0 {
        return false;
    }
    // SAFETY: for WM_COPYDATA, lParam points to a COPYDATASTRUCT that stays valid until the
    // window procedure returns.
    let cds = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
    if cds.dwData != MAGIC || cds.cbData > MAX_BYTES || (cds.cbData > 0 && cds.lpData.is_null()) {
        return false;
    }
    let bytes: &[u8] = if cds.cbData == 0 {
        &[]
    } else {
        // SAFETY: Windows copied `cbData` bytes to `lpData` for this process; they stay
        // valid until the window procedure returns, and are only read here.
        unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }
    };
    let args = decode(bytes);
    SLOT.with_borrow(|s| match s {
        Some(slot) => {
            let mut slot = lock(slot);
            match &slot.handler {
                Some(f) => f(args),
                None => slot.queued.push(args),
            }
            true
        }
        None => false,
    })
}

/// Sends `args` to the first copy's message window, looking for it for up to `find`.
fn forward(class: &[u16], args: &[String], find: Duration) -> Result<(), WinError> {
    let data = encode(args);
    let size = u32::try_from(data.len())
        .ok()
        .filter(|n| *n <= MAX_BYTES)
        .ok_or(WinError::failed("single instance: arguments too long"))?;
    let deadline = Instant::now() + find;
    let hwnd = loop {
        match instance_window(class) {
            Some(h) => break h,
            None if Instant::now() >= deadline => {
                return Err(WinError::failed(
                    "single instance: timed out waiting for the running copy",
                ));
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    send_to_window(hwnd, &data, size)
}

/// Delivers encoded `data` (`size` bytes) to `hwnd` via `WM_COPYDATA`.
fn send_to_window(hwnd: HWND, data: &[u8], size: u32) -> Result<(), WinError> {
    // This launch may hold the right to bring a window to the front (Windows started it for
    // a key press: the `ms-screenclip:` link); hand it to the running copy, whose
    // overlay must take the focus, also over an administrator window.
    let mut pid = 0u32;
    // SAFETY: `hwnd` was just found; `pid` is a live local. A window gone meanwhile makes
    // both calls fail harmlessly.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
    }
    let cds = COPYDATASTRUCT {
        dwData: MAGIC,
        cbData: size,
        lpData: data.as_ptr() as *mut _,
    };
    let mut result = 0usize;
    // SAFETY: `cds` and `data` outlive the call; Windows copies the bytes to the receiver
    // and only reads them.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM((&raw const cds) as isize),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            SEND_TIMEOUT_MS,
            Some(&mut result),
        )
    };
    if sent.0 == 0 {
        return Err(WinError::last("single instance: send the arguments"));
    }
    if result != 1 {
        return Err(WinError::failed(
            "single instance: the running copy refused the arguments",
        ));
    }
    Ok(())
}

/// Each argument as UTF-8 followed by a NUL byte. Command-line arguments cannot hold NUL.
fn encode(args: &[String]) -> Vec<u8> {
    let bytes = args.iter().map(|arg| arg.len() + 1).sum();
    let mut out = Vec::with_capacity(bytes);
    for a in args {
        out.extend_from_slice(a.as_bytes());
        out.push(0);
    }
    out
}

fn decode(bytes: &[u8]) -> Vec<String> {
    let mut args: Vec<String> = bytes
        .split(|b| *b == 0)
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect();
    // What follows the last NUL is empty.
    args.pop();
    args
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn instance_arguments_keep_empty_values_and_utf8_terminators() {
        assert!(encode(&[]).is_empty());
        let args = ["settings", "", "日本語", ""].map(str::to_owned);
        let bytes = encode(&args);
        assert_eq!(bytes, "settings\0\0日本語\0\0".as_bytes());
        assert_eq!(decode(&bytes), args);
    }

    #[test]
    fn instance_names_match_the_window_and_both_mutexes() {
        for (name, label) in [
            ("snip", "snip-instance-snip"),
            ("snip-ui", "snip-instance-snip-ui"),
            ("", "snip-instance-"),
            ("a\\ò\\日本😀", "snip-instance-a_ò_日本😀"),
        ] {
            let names = Names::with_namespace(name, |class| {
                assert_eq!(class, label);
                Some(format!("Private\\{class}-7"))
            });
            assert_eq!(names.class, wide(label));
            assert_eq!(names.claim(), wide(&format!("Private\\{label}-7")));
            assert_eq!(names.legacy, wide(&format!("Local\\{label}")));
            let fallback = Names::with_namespace(name, |_| None);
            assert_eq!(fallback.claim(), names.legacy);
            assert_eq!(fallback.class, names.class);
        }
    }

    /// Acknowledging Quit is not permission to end the process. The editor may
    /// still be asking, or its user may already have cancelled.
    #[test]
    fn uninstall_leaves_a_copy_that_accepted_quit_but_stayed_open() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};

        const CHILD: &str = "SNIP_TEST_CANCEL_QUIT_INSTANCE";
        if let Ok(name) = std::env::var(CHILD) {
            let Launch::First(guard) = single_instance(&name, &[]).unwrap() else {
                panic!("the test's instance is taken");
            };
            guard.on_args(|args| {
                assert_eq!(args, ["quit"]);
                println!("accepted quit");
            });
            println!("copy ready");
            std::io::stdin().read_line(&mut String::new()).unwrap();
            return;
        }

        let name = format!("cancel-quit-test-{}", std::process::id());
        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(&exe)
            .args([
                "--exact",
                "instance::tests::uninstall_leaves_a_copy_that_accepted_quit_but_stayed_open",
                "--nocapture",
            ])
            .env(CHILD, &name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap().contains("copy ready")));
        assert!(forward_to_running(&name, &["quit".to_owned()]).unwrap());
        assert!(lines.any(|l| l.unwrap().contains("accepted quit")));
        let image = exe.file_name().unwrap().to_str().unwrap();
        let removed = end_instance(&name, &[image], Duration::ZERO);
        let still_open = child.try_wait().unwrap().is_none();
        drop(child.stdin.take());
        let status = child.wait().unwrap();
        assert!(
            !removed && still_open && status.success(),
            "removed={removed}, {status}"
        );
    }

    /// The race behind the flaky `uninstall-cleanup` test (2026-12-02): Core answered the
    /// quit request and was ending between the window lookup and the look at its program
    /// file, which then cannot be read; it was taken for another program's.
    #[test]
    fn an_ended_copy_reads_as_ending_not_as_another_program() {
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/c", "exit"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // `child` keeps its handle until dropped, so the id is not reused meanwhile.
        let copy = process::open(child.id()).unwrap();
        child.wait().unwrap();
        assert_eq!(process::image_is_one_of(&copy, &["facet.exe"]), None);
    }

    /// Core's way to the windows helper: nothing to reach while no copy runs (Core
    /// then starts one), and the running copy's own handler gets the words, with no process
    /// started.
    #[test]
    fn forward_to_running_reaches_a_running_copy_or_says_none_runs() {
        let name = format!("forward-test-{}", std::process::id());
        let words = vec!["settings".to_owned(), "about".to_owned()];
        assert!(!forward_to_running(&name, &words).unwrap(), "no copy yet");

        let Launch::First(guard) = single_instance(&name, &[]).unwrap() else {
            panic!("the test's instance is taken");
        };
        let (tx, rx) = mpsc::channel();
        guard.on_args(move |args| {
            let _ = tx.send(args);
        });
        assert!(forward_to_running(&name, &words).unwrap());
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), words);

        drop(guard);
        assert!(
            !forward_to_running(&name, &words).unwrap(),
            "the copy ended"
        );
    }

    /// Reproduces the shutdown race where Copy 1 has closed its `HWND_MESSAGE` while still
    /// holding the named instance mutex: Copy 2 sees `ERROR_ALREADY_EXISTS`, retries claiming
    /// the mutex while waiting, and promotes cleanly to `Launch::First` once Copy 1 exits.
    #[test]
    fn second_launch_claims_instance_when_first_exits_during_wait() {
        let name = format!("shutdown-race-test-{}", std::process::id());
        let names = Names::of(&name);
        let held = try_claim_mutex(names.claim())
            .unwrap()
            .expect("fresh test mutex should be unclaimed");
        let releaser = std::thread::spawn(move || {
            // Past the first 20 ms retry, so the launch has seen the mutex taken.
            std::thread::sleep(Duration::from_millis(40));
            drop(held);
        });
        let launch = single_instance(&name, &[]).unwrap();
        releaser.join().unwrap();
        assert!(
            matches!(launch, Launch::First(_)),
            "second launch should promote to First once exiting copy drops the mutex"
        );
    }

    /// The session name is a sign for the installer: a copy that starts while an ending one
    /// still has it takes it a moment later, and frees it before its own private name.
    #[test]
    fn a_new_copy_takes_the_session_name_once_the_ending_one_has_let_it_go() {
        let name = format!("sign-test-{}", std::process::id());
        let names = Names::of(&name);
        assert!(names.private.is_some());
        let ending = try_claim_mutex(&names.legacy)
            .unwrap()
            .expect("a fresh name");
        let Launch::First(guard) = single_instance(&name, &[]).unwrap() else {
            panic!("the test's instance is taken");
        };
        drop(ending);
        let end = Instant::now() + Duration::from_secs(20);
        while mutex_free(&names.legacy) {
            assert!(Instant::now() < end, "the installer never sees this copy");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(guard);
        assert!(mutex_free(&names.legacy));
        assert!(wait_for_instance_free(&name, Duration::ZERO));
    }

    /// A few tries, then no more; none once the name is held.
    #[test]
    fn the_session_name_is_tried_for_a_few_times_only() {
        let name = wide(&format!("Local\\sign-tries-{}", std::process::id()));
        let other = try_claim_mutex(&name).unwrap();
        let mut sign = Sign::new(name.clone(), None);
        for wait in SIGN_WAITS {
            assert_eq!(sign.next_wait(), Some(wait));
            sign.try_again();
            assert!(sign.held.is_none(), "another still has it");
        }
        assert_eq!(sign.next_wait(), None);
        drop(other);
        let mut sign = Sign::new(name, None);
        sign.try_again();
        assert!(sign.held.is_some());
        assert_eq!(sign.next_wait(), None);
    }

    /// What the Low integrity child of the two tests below is told to be.
    const CHILD_VAR: &str = "SNIP_TEST_LOW_IMPOSTOR";

    /// Not a test of its own: run by the two tests below as their Low integrity child (a
    /// sandboxed program of the same user). It takes the instance's session name and makes
    /// a message window of its class, as an impostor would, and keeps them for 20 s.
    #[test]
    #[ignore = "the Low integrity child of the impostor tests"]
    fn low_integrity_impostor_child() {
        let Some(name) = std::env::var_os(CHILD_VAR) else {
            return;
        };
        let names = Names::of(&name.to_string_lossy());
        let _held = try_claim_mutex(&names.legacy);
        let thread = std::thread::spawn(move || {
            let slot = Arc::new(Mutex::new(Slot::default()));
            let (tx, _rx) = mpsc::channel();
            window_thread(&names.class, slot, None, &tx);
        });
        std::thread::sleep(Duration::from_secs(20));
        drop(thread);
    }

    /// Starts this test program again at Low integrity as [`low_integrity_impostor_child`]
    /// for instance `name`, and waits until its window is there.
    fn start_impostor(name: &str) -> snip_names::LowChild {
        let exe = std::env::current_exe().unwrap();
        let child = snip_names::LowChild::start(
            &exe,
            &[
                "--exact",
                "instance::tests::low_integrity_impostor_child",
                "--ignored",
            ],
            CHILD_VAR,
            name,
        )
        .expect("a Low integrity child starts");
        let class = Names::of(name).class;
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            // SAFETY: `class` is NUL-terminated and outlives the call.
            let any = unsafe {
                FindWindowExW(
                    Some(HWND_MESSAGE),
                    None,
                    PCWSTR(class.as_ptr()),
                    PCWSTR(class.as_ptr()),
                )
            };
            if let Ok(hwnd) = any {
                let mut pid = 0u32;
                // SAFETY: `pid` is a live local.
                unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
                if pid == child.pid {
                    return child;
                }
            }
            assert!(Instant::now() < end, "the impostor's window never came");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A Low integrity program that made the instance's window (and took its old session
    /// name) before Facet started is not taken for the running copy: the launch becomes the
    /// first copy and keeps its arguments.
    #[test]
    fn a_low_integrity_impostor_is_not_taken_for_the_running_copy() {
        let name = format!("impostor-first-{}", std::process::id());
        let _impostor = start_impostor(&name);
        let launch = single_instance(&name, &["capture".to_owned()]).unwrap();
        assert!(
            matches!(launch, Launch::First(_)),
            "the launch was handed over"
        );
    }

    /// With the real copy running, a Low integrity program's window of the same class is
    /// passed over: the words reach the real copy.
    #[test]
    fn a_low_integrity_window_does_not_take_the_running_copy_s_words() {
        let name = format!("impostor-beside-{}", std::process::id());
        let Launch::First(guard) = single_instance(&name, &[]).unwrap() else {
            panic!("the test's instance is taken");
        };
        let (tx, rx) = mpsc::channel();
        guard.on_args(move |args| {
            let _ = tx.send(args);
        });
        let _impostor = start_impostor(&name);
        let words = vec!["settings".to_owned()];
        for _ in 0..3 {
            assert!(forward_to_running(&name, &words).unwrap());
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), words);
        }
        assert!(!wait_for_instance_free(&name, Duration::ZERO));
        drop(guard);
        assert!(
            wait_for_instance_free(&name, Duration::from_secs(2)),
            "the impostor's window does not keep the instance taken"
        );
    }
}
