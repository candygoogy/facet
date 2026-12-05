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
//! [`RESTART_WINDOW_SECS`], then Core stays down.

use std::cell::Cell;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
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
        if self.unreadable {
            self.unreadable = false;
            self.times = [now_unix; MAX_RESTARTS];
            self.len = MAX_RESTARTS;
            let _ = self.write();
            return false;
        }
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

    /// Forgets every attempt, in the file too. Called once Core has run well for a while.
    pub fn clear(&mut self) {
        self.len = 0;
        self.unreadable = false;
        if let Some(f) = &mut self.file {
            let _ = f.set_len(0);
        }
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
        // The panic has allocated already (its payload, the hooks' records).
        let reason = format!("panic: {info}");
        crash(&reason, PANIC_EXIT_CODE);
    }));
    // SAFETY: `exception_filter` has the signature of a top-level exception filter and lives
    // as long as the program. The previous filter is replaced on purpose.
    let _ = unsafe { SetUnhandledExceptionFilter(Some(exception_filter)) };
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

/// Runs `on_crash` once and ends the process with `exit_code`.
fn crash(reason: &str, exit_code: u32) -> ! {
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
    let mut buf = [0u8; 96];
    let mut out = Cursor::new(&mut buf[..]);
    let _ = write!(out, "unhandled exception {code:#010x} at {address:#x}");
    let n = usize::try_from(out.position()).unwrap_or(0);
    let reason = std::str::from_utf8(&buf[..n]).unwrap_or("unhandled exception");
    crash(reason, code)
}

/// Starts `exe` with `args`, detached: nothing is inherited but the environment, and this
/// process does not wait for it.
pub fn relaunch(exe: &Path, args: &[&str]) -> Result<(), WinError> {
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
    Ok(())
}

/// Appends `arg` as one command-line argument, quoted the way `CommandLineToArgvW` reads it
/// back when it holds a space, a tab or a quote.
fn push_quoted(line: &mut String, arg: &str) {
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
        g.clear();
        let mut again = RestartGuard::open(&file);
        assert!(again.may_restart(30));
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
