//! Restart after a crash: the crash handlers, the loop guard and the
//! relaunch.
//!
//! A crash is a Rust panic that nothing catches ([`catch_panic`] marks the ones that are
//! caught) or a Windows exception that nothing handles. [`install_crash_handlers`] runs the
//! caller's `on_crash` once with the reason, then ends the process at once with
//! `TerminateProcess`: no unwinding through a broken program, no Windows error dialog, and
//! the single-instance name is freed for the copy `on_crash` may have started.
//!
//! [`RestartGuard`] keeps the restarts in `<data_dir>\restarts.txt`, one Unix time per line,
//! so that the count survives the process: at most [`MAX_RESTARTS`] in any
//! [`RESTART_WINDOW_SECS`] or in one chain of unsuccessful restarts.

use std::cell::Cell;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HMODULE};
use windows::Win32::System::Diagnostics::Debug::{
    EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, RtlCaptureStackBackTrace,
    SetUnhandledExceptionFilter,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    CreateProcessW, GetCurrentProcess, GetCurrentThreadId, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess,
};
use windows::core::{PCWSTR, PWSTR};

use crate::{WinError, remove_keyboard_hooks};

/// The most restarts in any [`RESTART_WINDOW_SECS`].
pub const MAX_RESTARTS: usize = 3;
/// The window [`MAX_RESTARTS`] counts in: 5 minutes.
pub const RESTART_WINDOW_SECS: u64 = 300;
/// The exit code of a process ended by a panic, as Rust's own.
const PANIC_EXIT_CODE: u32 = 101;
/// How long a thread that crashes while another one handles a crash waits for that one to
/// end the process before ending it itself.
const OTHER_CRASH_WAIT: Duration = Duration::from_secs(10);

/// Counts the restarts after crashes, in a file, so that a program that keeps crashing stops
/// being restarted.
pub struct RestartGuard {
    /// Open from [`RestartGuard::open`] on, so that [`RestartGuard::may_restart`] opens
    /// nothing in a crash. `None` when it could not be opened: no restart can be recorded,
    /// so none is allowed.
    file: Option<File>,
    /// The recorded attempts, oldest first; only the first `len` count.
    times: [u64; MAX_RESTARTS],
    len: usize,
    /// The file held something other than a list of times: it counts as
    /// [`MAX_RESTARTS`] attempts just now, so a damaged file never allows a loop.
    unreadable: bool,
}

impl RestartGuard {
    /// Opens (or creates) the guard's file and reads the attempts recorded in it.
    pub fn open(file: &Path) -> RestartGuard {
        let mut guard = RestartGuard {
            file: None,
            times: [0; MAX_RESTARTS],
            len: 0,
            unreadable: false,
        };
        let Ok(mut f) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(file)
        else {
            return guard;
        };
        let mut text = String::new();
        match f.read_to_string(&mut text) {
            Ok(_) => match parse_times(&text) {
                Some(times) => {
                    // The latest ones, oldest first.
                    let skip = times.len().saturating_sub(MAX_RESTARTS);
                    for t in times.into_iter().skip(skip) {
                        guard.push(t);
                    }
                }
                None => guard.unreadable = true,
            },
            Err(_) => guard.unreadable = true,
        }
        guard.file = Some(f);
        guard
    }

    /// Whether Core may restart now (`now_unix`, seconds since 1970): true at most
    /// [`MAX_RESTARTS`] times in any [`RESTART_WINDOW_SECS`]. A true answer is recorded in
    /// the file first; when it cannot be, the answer is false.
    ///
    /// Allocates nothing and takes no lock, so a crash handler can call it.
    pub fn may_restart(&mut self, now_unix: u64) -> bool {
        // Keep the attempts still inside the window, before or after now: one less than a
        // window ahead (the clock went back a little) counts as recent, one further ahead
        // (it went back a long way) as stale.
        let mut kept = 0;
        for i in 0..self.len {
            let t = self.times[i];
            if now_unix.abs_diff(t) < RESTART_WINDOW_SECS {
                self.times[kept] = t;
                kept += 1;
            }
        }
        self.len = kept;
        self.may_restart_again(now_unix)
    }

    /// An automatic replacement failed before proving healthy. Count the whole chain:
    /// three slow hangs can span more than five minutes without a single healthy run.
    pub fn may_restart_again(&mut self, now_unix: u64) -> bool {
        if self.unreadable {
            self.unreadable = false;
            self.times = [now_unix; MAX_RESTARTS];
            self.len = MAX_RESTARTS;
            let _ = self.write();
            return false;
        }
        if self.len >= MAX_RESTARTS {
            return false;
        }
        self.push(now_unix);
        if self.write().is_err() {
            // Not recorded: the next copy could not count it, which could make a loop.
            self.len -= 1;
            return false;
        }
        true
    }

    fn push(&mut self, t: u64) {
        if self.len < MAX_RESTARTS {
            self.times[self.len] = t;
            self.len += 1;
        }
    }

    /// Writes the attempts over the file, from a buffer on the stack.
    fn write(&mut self) -> std::io::Result<()> {
        let Some(f) = &mut self.file else {
            return Err(std::io::ErrorKind::NotFound.into());
        };
        // Up to 3 numbers of up to 20 digits, each with its line end.
        let mut buf = [0u8; MAX_RESTARTS * 21];
        let mut out = Cursor::new(&mut buf[..]);
        for t in &self.times[..self.len] {
            writeln!(out, "{t}")?;
        }
        let n = usize::try_from(out.position()).unwrap_or(0);
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&buf[..n])?;
        f.set_len(n as u64)
    }
}

/// The times in the guard's file, sorted; `None` when a line is not a number.
fn parse_times(text: &str) -> Option<Vec<u64>> {
    let mut times = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| l.parse::<u64>().ok())
        .collect::<Option<Vec<u64>>>()?;
    times.sort_unstable();
    Some(times)
}

/// What [`install_crash_handlers`] was given.
type OnCrash = Box<dyn Fn(&str) + Send + Sync>;
static ON_CRASH: OnceLock<OnCrash> = OnceLock::new();
/// The thread handling a crash; 0 while none is.
static CRASH_THREAD: AtomicU32 = AtomicU32::new(0);
/// Set once a crash is being handled.
static CRASHING: AtomicBool = AtomicBool::new(false);
/// Set by [`install_crash_records`]: once `on_crash` has run, the crash goes on as it
/// would without the handlers.
static LEAVE_TO_WINDOWS: AtomicBool = AtomicBool::new(false);
/// How long a crash's reason may be, with its stack: it is formatted on the stack.
const REASON_BYTES: usize = 4096;
/// How many stack frames a crash's reason lists at most.
const FRAMES: usize = 48;

thread_local! {
    /// How many [`catch_panic`] calls this thread is inside.
    static CATCHING: Cell<u32> = const { Cell::new(0) };
}

/// Calls `on_crash` with the reason on a Rust panic that nothing catches and on a Windows
/// exception that nothing handles, then ends the process at once. Call it once, early;
/// later calls change nothing.
///
/// `on_crash` runs on the crashing thread, at most once per process, and must not panic.
/// For an exception the reason is formatted on the stack and nothing is allocated before
/// `on_crash`; the program may be broken, so `on_crash` should do as little as it can.
/// Panic hooks set before this call still run first.
pub fn install_crash_handlers(on_crash: impl Fn(&str) + Send + Sync + 'static) {
    if ON_CRASH.set(Box::new(on_crash)).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let caught = panic_is_caught();
        if !caught {
            // Before the earlier hooks, which may take a while symbolising a backtrace: on
            // the keyboard hook's own thread every key would wait for them.
            remove_keyboard_hooks();
        }
        previous(info);
        if caught {
            return;
        }
        let mut buf = [0u8; REASON_BYTES];
        let mut out = Cursor::new(&mut buf[..]);
        let _ = write!(out, "panic");
        write_stack(&mut out);
        crash(written(&out), PANIC_EXIT_CODE);
    }));
    // SAFETY: `exception_filter` has the signature of a top-level exception filter and lives
    // as long as the program. The previous filter is replaced on purpose.
    let _ = unsafe { SetUnhandledExceptionFilter(Some(exception_filter)) };
}

/// Like [`install_crash_handlers`], for a program that is not restarted (facet-ui): calls
/// `on_crash` once with the reason, which names the module and offset of the fault and of
/// each frame of the stack, then lets the crash go on as it would without the handlers. A
/// panic that nothing catches ends its thread (the process from the main thread), and
/// Windows handles an exception as it does any program's: its error report and memory dump.
pub fn install_crash_records(on_crash: impl Fn(&str) + Send + Sync + 'static) {
    if ON_CRASH.set(Box::new(on_crash)).is_err() {
        return;
    }
    LEAVE_TO_WINDOWS.store(true, Ordering::Release);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        if panic_is_caught() {
            return;
        }
        let mut buf = [0u8; REASON_BYTES];
        let mut out = Cursor::new(&mut buf[..]);
        let _ = write!(out, "panic");
        write_stack(&mut out);
        record_once(written(&out));
    }));
    // SAFETY: as in `install_crash_handlers`.
    let _ = unsafe { SetUnhandledExceptionFilter(Some(exception_filter)) };
}

/// Runs `on_crash` with `reason` for the first crash of the process only.
fn record_once(reason: &str) {
    if CRASHING.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Some(on_crash) = ON_CRASH.get() {
        on_crash(reason);
    }
}

/// What `out` has written, as text (cut back to whole characters).
fn written<'a>(out: &'a Cursor<&mut [u8]>) -> &'a str {
    let buf: &[u8] = out.get_ref();
    let n = usize::try_from(out.position()).unwrap_or(0).min(buf.len());
    match std::str::from_utf8(&buf[..n]) {
        Ok(text) => text,
        Err(e) => std::str::from_utf8(&buf[..e.valid_up_to()]).unwrap_or(""),
    }
}

/// Writes where `address` is: the file name of the module holding it and the offset in it
/// (`facet-ui.exe+0x858eb2`, which the build's .pdb turns into a function and a line), or
/// a fixed label outside every module. Opens and allocates nothing.
fn write_place(out: &mut Cursor<&mut [u8]>, address: usize) {
    let mut module = HMODULE::default();
    // SAFETY: with FROM_ADDRESS the name is an address inside the module, never read as a
    // string; UNCHANGED_REFCOUNT takes no reference, so nothing is to be freed.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address as *const u16),
            &mut module,
        )
    }
    .is_ok();
    if !found {
        let _ = write!(out, "unknown module");
        return;
    }
    let mut path = [0u16; 260];
    // SAFETY: a module of this process; the buffer's length is passed with it.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut path) } as usize;
    let path = &path[..len.min(path.len())];
    let file = path
        .rsplit(|&c| c == u16::from(b'\\'))
        .next()
        .unwrap_or(path);
    for c in char::decode_utf16(file.iter().copied()) {
        let _ = write!(out, "{}", c.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    let _ = write!(out, "+{:#x}", address.wrapping_sub(module.0 as usize));
}

/// Writes the calling thread's stack, one return address a line with [`write_place`]. In
/// the exception filter it runs through Windows' exception dispatch into the frames of
/// the fault.
fn write_stack(out: &mut Cursor<&mut [u8]>) {
    let mut frames = [std::ptr::null_mut(); FRAMES];
    // SAFETY: the buffer's length is passed with it; no hash is asked for.
    let n = unsafe { RtlCaptureStackBackTrace(0, &mut frames, None) } as usize;
    let _ = write!(out, "\nstack:");
    for &frame in &frames[..n.min(FRAMES)] {
        let _ = write!(out, "\n  ");
        write_place(out, frame as usize);
    }
}

/// Runs `f` and catches a panic in it, as `std::panic::catch_unwind` does; the crash
/// handlers take such a panic as handled, not as a crash.
pub fn catch_panic<R>(f: impl FnOnce() -> R + std::panic::UnwindSafe) -> std::thread::Result<R> {
    let _ = CATCHING.try_with(|c| c.set(c.get() + 1));
    let result = std::panic::catch_unwind(f);
    let _ = CATCHING.try_with(|c| c.set(c.get().saturating_sub(1)));
    result
}

fn panic_is_caught() -> bool {
    CATCHING.try_with(|c| c.get() > 0).unwrap_or(false)
}

/// Only Core installs the terminating handlers. A library user or test without
/// those handlers must never be terminated by the window observer.
pub(crate) fn restarts_on_crash() -> bool {
    ON_CRASH.get().is_some() && !LEAVE_TO_WINDOWS.load(Ordering::Acquire)
}

/// Runs `on_crash` once and ends the process with `exit_code`.
pub(crate) fn crash(reason: &str, exit_code: u32) -> ! {
    // SAFETY: plain call.
    let me = unsafe { GetCurrentThreadId() };
    if CRASHING.swap(true, Ordering::AcqRel) {
        if CRASH_THREAD.load(Ordering::Acquire) != me {
            // Another thread is handling a crash and will end the process; give it time.
            std::thread::sleep(OTHER_CRASH_WAIT);
        }
        // This thread crashed again inside `on_crash`, or the other one is stuck.
        end_process(exit_code);
    }
    CRASH_THREAD.store(me, Ordering::Release);
    if let Some(on_crash) = ON_CRASH.get() {
        on_crash(reason);
    }
    end_process(exit_code)
}

fn end_process(exit_code: u32) -> ! {
    // SAFETY: the pseudo-handle of this process; ending it ends this thread too.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), exit_code) };
    std::process::abort()
}

/// The top-level exception filter: a Windows exception nothing handled.
unsafe extern "system" fn exception_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    let (mut code, mut address) = (0u32, 0usize);
    if !info.is_null() {
        // SAFETY: Windows passes valid exception pointers to the filter, for the call.
        let record = unsafe { (*info).ExceptionRecord };
        if !record.is_null() {
            // SAFETY: as above; the record lives through the call.
            let r = unsafe { &*record };
            code = r.ExceptionCode.0 as u32;
            address = r.ExceptionAddress as usize;
        }
    }
    let mut buf = [0u8; REASON_BYTES];
    let mut out = Cursor::new(&mut buf[..]);
    let _ = write!(out, "unhandled exception {code:#010x} at ");
    write_place(&mut out, address);
    write_stack(&mut out);
    let reason = written(&out);
    if LEAVE_TO_WINDOWS.load(Ordering::Acquire) {
        record_once(reason);
        return EXCEPTION_CONTINUE_SEARCH;
    }
    crash(reason, code)
}

/// Shared by the processes. Rotate at startup with room for a final crash.
const ROTATE_AT: u64 = 1024 * 1024;
const MAX_BYTES: u64 = ROTATE_AT * 2;
const CRASH_FILE: &str = "panic.log";

// Older releases did not bound this file. Keep its newest records, using
// a same-directory replacement so a failed copy leaves the backup intact.
fn bound_backup(path: &Path) -> std::io::Result<()> {
    let mut old = File::open(path)?;
    if old.metadata()?.len() <= MAX_BYTES {
        return Ok(());
    }
    old.seek(SeekFrom::End(-(ROTATE_AT as i64)))?;
    let mut tail = Vec::new();
    old.take(ROTATE_AT).read_to_end(&mut tail)?;
    let start = tail
        .windows(5)
        .position(|w| w == b"\n--- ")
        .map_or(0, |p| p + 1);
    let temp = path.with_extension("log.trim");
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        out.write_all(b"[earlier crash records omitted]\n")?;
        out.write_all(&tail[start..])?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

/// Crash records, in `panic.log` beside the panic records: the file is opened when the
/// program starts, and a record is written from a buffer on the stack, so writing one in a crash
/// opens and allocates nothing.
pub struct CrashLog {
    file: Option<File>,
}

impl CrashLog {
    /// Opens `logs_dir\panic.log` for appending; without it, records are dropped.
    pub fn open(logs_dir: &Path) -> CrashLog {
        let path = logs_dir.join(CRASH_FILE);
        if path.metadata().is_ok_and(|m| m.len() >= ROTATE_AT) {
            // Failure leaves the existing file intact. Never truncate a shared handle.
            let _ = std::fs::rename(&path, logs_dir.join("panic.previous.log"));
        }
        let _ = bound_backup(&logs_dir.join("panic.previous.log"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            // Core, UI and video can append together. A later helper must
            // not rotate a live writer into an obsolete, replaceable file.
            .share_mode(3)
            .open(path)
            .ok();
        CrashLog { file }
    }

    /// Record a contained panic without the payload, which can include user data.
    pub fn caught_panic(&self) {
        if panic_is_caught() {
            self.write(b"caught panic\n", MAX_BYTES - 64 * 1024);
        }
    }

    /// Starts a crash record: the local time and the reason.
    pub fn crashed(&self, reason: &str) {
        // SAFETY: plain call.
        let t = unsafe { GetLocalTime() };
        let mut buf = [0u8; REASON_BYTES + 96];
        let mut head = Cursor::new(&mut buf[..]);
        let _ = writeln!(
            head,
            "--- {:04}-{:02}-{:02} {:02}:{:02}:{:02} crash",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
        let end = reason.floor_char_boundary(REASON_BYTES);
        let _ = head.write_all(&reason.as_bytes()[..end]);
        if end == REASON_BYTES || end < reason.len() {
            let _ = head.write_all(b" [truncated]");
        }
        let _ = head.write_all(b"\n");
        self.write(written(&head).as_bytes(), MAX_BYTES);
    }

    /// Ends the record with what was done about the crash.
    pub fn outcome(&self, text: &str) {
        let mut buf = [0u8; 512];
        let mut line = Cursor::new(&mut buf[..]);
        let _ = writeln!(line, "{}", &text[..text.floor_char_boundary(511)]);
        self.write(written(&line).as_bytes(), MAX_BYTES);
    }

    fn write(&self, bytes: &[u8], limit: u64) {
        if let Some(mut f) = self.file.as_ref()
            && let Ok(meta) = f.metadata()
        {
            let available = limit.saturating_sub(meta.len());
            if bytes.len() as u64 <= available {
                let _ = f.write_all(bytes);
            } else if limit == MAX_BYTES && bytes.starts_with(b"--- ") {
                let marker = b"[crash record truncated]\n";
                if marker.len() as u64 <= available {
                    let _ = f.write_all(marker);
                }
            }
        }
    }
}

/// Starts `exe` with `args`, detached: nothing is inherited but the environment, and this
/// process does not wait for it.
pub fn relaunch(exe: &Path, args: &[&str]) -> Result<(), WinError> {
    relaunch_ids(exe, args).map(|_| ())
}

/// A process [`relaunch_ids`] started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Started {
    /// Its process id.
    pub pid: u32,
    /// Its first thread's id.
    pub thread: u32,
}

/// [`relaunch`], giving the new process's ids: a right to the foreground can then be handed
/// to that process alone ([`crate::allow_foreground_once_ready`]).
pub fn relaunch_ids(exe: &Path, args: &[&str]) -> Result<Started, WinError> {
    let app: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut line = String::new();
    line.push('"');
    line.push_str(&exe.to_string_lossy());
    line.push('"');
    for a in args {
        line.push(' ');
        push_quoted(&mut line, a);
    }
    let mut line: Vec<u16> = line.encode_utf16().chain([0]).collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: `app` and `line` are NUL-terminated and outlive the call, and `line` is
    // writable as CreateProcessW requires; `startup` and `info` are valid for the call.
    // No handle is inherited.
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            None,
            &startup,
            &mut info,
        )
    }
    .map_err(|e| WinError::from_win("CreateProcessW", &e))?;
    // SAFETY: both handles came from CreateProcessW and are not used afterwards.
    unsafe {
        let _ = CloseHandle(info.hThread);
        let _ = CloseHandle(info.hProcess);
    }
    Ok(Started {
        pid: info.dwProcessId,
        thread: info.dwThreadId,
    })
}

/// Appends `arg` as one command-line argument, quoted the way `CommandLineToArgvW` reads it
/// back when it holds a space, a tab or a quote.
pub fn push_quoted(line: &mut String, arg: &str) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        line.push_str(arg);
        return;
    }
    line.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // Each backslash before a quote doubles, and the quote is escaped.
                line.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                backslashes = 0;
            }
            _ => {
                line.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
            }
        }
        if c != '\\' {
            line.push(c);
        }
    }
    // Backslashes before the closing quote double too.
    line.extend(std::iter::repeat_n('\\', backslashes * 2));
    line.push('"');
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::PathBuf;

    use super::*;

    #[test]
    fn copy_jobs_and_their_bands_are_marked_as_catching_panics() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Ask the same question as the crash hook, without installing a hook
        // or raising an exception in this process.
        assert!(!panic_is_caught());
        let copying = crate::copy_off_thread(|_| panic_is_caught(), None);
        let background = crate::background_off_thread(|_| panic_is_caught(), None);
        let missing = AtomicUsize::new(0);
        let check = |_| {
            if !panic_is_caught() {
                missing.fetch_add(1, Ordering::Relaxed);
            }
        };
        assert!(crate::split(257, &check));
        assert!(crate::split_background(257, &check));
        assert!(crate::split(1, &|_| {
            assert!(crate::split_background(1, &check));
        }));
        let got = (copying.wait(), background.wait(), missing.into_inner());
        assert_eq!(got, (Some(true), Some(true), 0));
        assert!(!panic_is_caught());
    }

    /// A real access violation under [`install_crash_records`]: the record names the
    /// exception, its module and offset, and the stack, and the process still ends with the
    /// exception's code, Windows handling it. Ignored: it makes a Windows error report (its
    /// dialog off). Run just this test with
    /// `cargo test -p snip-win --lib -- --ignored --exact restart::tests::an_access_violation_leaves_a_record_then_goes_to_windows`.
    #[test]
    #[ignore = "makes a Windows error report"]
    fn an_access_violation_leaves_a_record_then_goes_to_windows() {
        const CHILD: &str = "SNIP_CRASH_RECORD_CHILD";
        if let Some(dir) = std::env::var_os(CHILD) {
            // SAFETY: plain call: no error dialog for this process.
            unsafe {
                windows::Win32::System::Diagnostics::Debug::SetErrorMode(
                    windows::Win32::System::Diagnostics::Debug::SEM_NOGPFAULTERRORBOX,
                )
            };
            let log = CrashLog::open(Path::new(&dir));
            install_crash_records(move |reason| log.crashed(reason));
            // SAFETY: none; the write faults on purpose.
            unsafe { std::ptr::write_volatile(std::ptr::null_mut::<u32>(), 1) };
            unreachable!();
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-win-crash-record-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "restart::tests::an_access_violation_leaves_a_record_then_goes_to_windows",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, &dir)
            .status()
            .unwrap();
        let record = std::fs::read_to_string(dir.join(CRASH_FILE)).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            status.code().map(|c| c as u32),
            Some(0xc000_0005),
            "{record}"
        );
        assert!(record.starts_with("--- ") && record.lines().next().unwrap().ends_with(" crash"));
        assert!(
            record.contains("unhandled exception 0xc0000005 at "),
            "{record}"
        );
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        assert!(record.contains(&format!("\n  {name}+0x")), "{record}");
    }

    /// A crash's place reads as the module's file name and the offset in it, which the
    /// build's .pdb resolves; an unmapped address stays private. The stack names
    /// this test program among its frames.
    #[test]
    fn a_crash_names_the_module_and_offset_of_its_places() {
        let place = |address: usize| {
            let mut buf = [0u8; 512];
            let mut out = Cursor::new(&mut buf[..]);
            write_place(&mut out, address);
            written(&out).to_owned()
        };
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        let address = a_crash_names_the_module_and_offset_of_its_places as fn() as usize;
        let mut base = HMODULE::default();
        // SAFETY: as in `write_place`.
        unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                PCWSTR(address as *const u16),
                &mut base,
            )
        }
        .unwrap();
        assert_eq!(
            place(address),
            format!("{name}+{:#x}", address - base.0 as usize)
        );
        assert_eq!(place(0x10), "unknown module");
        let mut buf = [0u8; REASON_BYTES];
        let mut out = Cursor::new(&mut buf[..]);
        write_stack(&mut out);
        let stack = written(&out);
        assert!(stack.starts_with("\nstack:"), "{stack}");
        assert!(stack.contains(&format!("\n  {name}+0x")), "{stack}");
    }

    /// A guard file of its own, under the workspace target folder on D:.
    fn guard_file(test: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-win-restart-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("restarts.txt")
    }

    #[test]
    fn three_restarts_then_no_more() {
        // Each crash is a new process: each attempt opens the file afresh.
        let file = guard_file("three");
        let answers: Vec<bool> = [0, 10, 20, 30]
            .into_iter()
            .map(|t| RestartGuard::open(&file).may_restart(t))
            .collect();
        assert_eq!(answers, [true, true, true, false]);
    }

    #[test]
    fn window_slides() {
        let file = guard_file("slides");
        let mut g = RestartGuard::open(&file);
        assert!(g.may_restart(0));
        assert!(g.may_restart(10));
        assert!(g.may_restart(20));
        assert!(RestartGuard::open(&file).may_restart(301));
        // The clock went back: attempts a little ahead still count, those more than a
        // window ahead do not.
        let file = guard_file("slides-back");
        let mut g = RestartGuard::open(&file);
        for t in [1000, 1010, 1020] {
            assert!(g.may_restart(t));
        }
        assert!(!RestartGuard::open(&file).may_restart(900));
        assert!(RestartGuard::open(&file).may_restart(600));
    }

    #[test]
    fn clear_resets() {
        let file = guard_file("clear");
        let mut g = RestartGuard::open(&file);
        for t in [0, 10, 20] {
            assert!(g.may_restart(t));
        }
        // A whole healthy window clears all three, including on disk for the next copy.
        assert!(g.may_restart(320));
        let mut again = RestartGuard::open(&file);
        assert!(again.may_restart_again(321));
        assert!(again.may_restart_again(322));
        assert!(!again.may_restart_again(323));
    }

    #[test]
    fn unreadable_guard_file_allows_no_restart_loop() {
        let file = guard_file("garbage");
        std::fs::write(&file, b"\xff\x00 not a time\n12\n").unwrap();
        assert!(!RestartGuard::open(&file).may_restart(1000));
        // The file now says three attempts just then: still none a minute later.
        assert!(!RestartGuard::open(&file).may_restart(1060));
    }
}
