//! Restart after a crash, with real facet.exe processes built with the
//! `crash-test` feature.
//!
//! Each test gives its copies a data folder of their own (`SNIP_DATA_DIR`, under the target
//! folder), `SNIP_NO_SYSTEM_CHANGES=1`, and a settings file that takes no key: no copy
//! installs a keyboard hook or a hotkey, changes a Windows setting, touches the user's
//! settings or journal, or meets the user's own copy (the single instance is per data
//! folder). Core shows nothing at a start. A test only ever ends the processes it started
//! and the copies those restarted, found by their parent and held by handle, so a process
//! id is never reused under it.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use snip_win::test_copy::{KeptApartBy, test_command_with_others};
use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
use windows::Win32::Foundation::{HANDLE, STILL_ACTIVE, UNICODE_STRING};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
};
use windows::core::PWSTR;

const EXE: &str = env!("CARGO_BIN_EXE_facet");
/// Every key takeover off: no keyboard hook, no hotkey.
const SETTINGS: &str = "[shortcuts]\ntake_screenshot_key = false\ntake_record_key = false\n\
                        take_print_screen = false\ntake_window_key = false\ntake_text_key = false\n\
                        take_picker_key = false\n";
const POLL: Duration = Duration::from_millis(50);

/// One copy of facet.exe a test started or saw restarted.
struct Copy {
    pid: u32,
    line: String,
    handle: OwnedHandle,
    /// For a copy the test started itself.
    child: Option<Child>,
}

impl Copy {
    fn running(&self) -> bool {
        let mut code = 0u32;
        // SAFETY: `handle` is an open process handle with query access; `code` is a local.
        unsafe { GetExitCodeProcess(HANDLE(self.handle.as_raw_handle()), &mut code) }.is_ok()
            && code == STILL_ACTIVE.0 as u32
    }
}

/// The copies of one test, in a data folder of their own.
struct Family {
    dir: PathBuf,
    exe: String,
    seen: Vec<Copy>,
}

impl Family {
    fn new(test: &str) -> Family {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("snip-core-crash-{}-{test}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.toml"), SETTINGS).unwrap();
        Family {
            dir,
            exe: plain_path(&std::fs::canonicalize(EXE).unwrap()),
            seen: Vec::new(),
        }
    }

    fn command(&self, args: &[&str]) -> Command {
        // Require the debug-only marker even for the restarted copy. This also chooses
        // headless Options, with no keyboard, renderer or clipboard owner.
        let mut c = test_command_with_others(Path::new(EXE), KeptApartBy::TestRegistry)
            .unwrap_or_else(|why| panic!("{why}"));
        c.args(args)
            .env("SNIP_DATA_DIR", &self.dir)
            .env(
                "SNIP_TEST_REGISTRY",
                format!("crash-{}", std::process::id()),
            )
            .env("SNIP_NO_SYSTEM_CHANGES", "1")
            .env_remove("SNIP_CRASH_TEST")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    }

    /// Starts a copy; with `crash`, it and every copy restarted after it crash
    /// (`SNIP_CRASH_TEST`).
    fn start(&mut self, args: &[&str], crash: Option<&str>) {
        let mut c = self.command(args);
        if let Some(kind) = crash {
            c.env("SNIP_CRASH_TEST", kind);
        }
        let child = c.spawn().unwrap();
        let pid = child.id();
        let handle = open(pid).expect("the copy just started");
        let line = command_line(&handle).unwrap_or_default();
        self.seen.push(Copy {
            pid,
            line,
            handle,
            child: Some(child),
        });
    }

    /// Adds the facet.exe processes whose parent is a copy already seen.
    fn scan(&mut self) {
        // SAFETY: plain call; the snapshot handle is owned below.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.unwrap();
        // SAFETY: a handle just returned, owned by nothing else.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let snap = HANDLE(snapshot.as_raw_handle());
        // SAFETY: `entry` is valid with its size set, for each call.
        let mut more = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
        while more {
            let name = until_nul(&entry.szExeFile);
            let pid = entry.th32ProcessID;
            if name.eq_ignore_ascii_case("facet.exe")
                && self.seen.iter().any(|c| c.pid == entry.th32ParentProcessID)
                && self.seen.iter().all(|c| c.pid != pid)
                && let Some(handle) = open(pid)
                && image_path(&handle).is_some_and(|p| p.eq_ignore_ascii_case(&self.exe))
            {
                let line = command_line(&handle).unwrap_or_default();
                self.seen.push(Copy {
                    pid,
                    line,
                    handle,
                    child: None,
                });
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
        }
    }

    fn running(&self) -> Vec<&Copy> {
        self.seen.iter().filter(|c| c.running()).collect()
    }

    /// Scans until `done` holds or `limit` has passed; true if it held.
    fn watch(&mut self, limit: Duration, done: impl Fn(&Family) -> bool) -> bool {
        let end = Instant::now() + limit;
        loop {
            self.scan();
            if done(self) {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(POLL);
        }
    }

    /// Scans for `time`, whatever happens.
    fn wait(&mut self, time: Duration) {
        self.watch(time, |_| false);
    }

    fn panic_log(&self) -> String {
        std::fs::read_to_string(self.dir.join("logs").join("panic.log")).unwrap_or_default()
    }

    /// How many crash records `logs\panic.log` holds, and how many of them restarted Core.
    fn crash_records(&self) -> (usize, usize) {
        let log = self.panic_log();
        let crashes = log
            .lines()
            .filter(|l| l.starts_with("--- ") && l.ends_with(" crash"))
            .count();
        (crashes, log.lines().filter(|l| *l == "restarted").count())
    }
}

impl Drop for Family {
    fn drop(&mut self) {
        // Asked to quit first, as the user would; then ended.
        if !self.running().is_empty()
            && let Ok(mut quit) = self.command(&["quit"]).spawn()
        {
            let _ = quit.wait();
        }
        let _ = self.watch(Duration::from_secs(5), |f| f.running().is_empty());
        for c in self.running() {
            // SAFETY: a handle this test opened with terminate access, to a copy it started
            // or one of those restarted.
            let _ = unsafe { TerminateProcess(HANDLE(c.handle.as_raw_handle()), 1) };
        }
        let _ = self.watch(Duration::from_secs(5), |f| f.running().is_empty());
        for child in self.seen.iter_mut().filter_map(|c| c.child.as_mut()) {
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn open(pid: u32) -> Option<OwnedHandle> {
    // SAFETY: plain call; the handle is owned below.
    let h = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
            false,
            pid,
        )
    }
    .ok()?;
    // SAFETY: a handle just returned, owned by nothing else.
    Some(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

/// The process's command line.
fn command_line(process: &OwnedHandle) -> Option<String> {
    // u64s, so the UNICODE_STRING at its start is aligned.
    let mut buf = vec![0u64; 2048];
    let mut len = 0u32;
    // SAFETY: `buf` is writable for the length given; `len` is a local.
    let status = unsafe {
        NtQueryInformationProcess(
            HANDLE(process.as_raw_handle()),
            ProcessCommandLineInformation,
            buf.as_mut_ptr().cast(),
            u32::try_from(buf.len() * 8).unwrap(),
            &mut len,
        )
    };
    if status.0 < 0 {
        return None;
    }
    // SAFETY: on success the buffer starts with a UNICODE_STRING whose text lies in the same
    // buffer.
    let text = unsafe {
        let s = &*(buf.as_ptr() as *const UNICODE_STRING);
        std::slice::from_raw_parts(s.Buffer.0, usize::from(s.Length) / 2)
    };
    Some(String::from_utf16_lossy(text))
}

fn image_path(process: &OwnedHandle) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    // SAFETY: `buf` holds `size` characters; `size` is a local.
    unsafe {
        QueryFullProcessImageNameW(
            HANDLE(process.as_raw_handle()),
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
    }
    .ok()?;
    Some(String::from_utf16_lossy(&buf[..size as usize]))
}

/// A canonical path without its `\\?\` prefix, as Windows reports image paths.
fn plain_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

fn until_nul(chars: &[u16]) -> String {
    let n = chars.iter().position(|c| *c == 0).unwrap_or(chars.len());
    String::from_utf16_lossy(&chars[..n])
}

/// Starts a copy that fails with `kind`. Within 5 s of the crash exactly one copy
/// runs, started with `--restarted`, and it stays.
fn one_new_process_after(kind: &str) {
    let mut f = Family::new(kind);
    f.start(&["--crash-test", kind], None);
    let limit = if kind == "hang" { 35 } else { 20 };
    assert!(
        f.watch(Duration::from_secs(limit), |f| !f.seen[0].running()),
        "the first copy did not crash"
    );
    assert!(
        f.watch(Duration::from_secs(5), |f| f.running().len() == 1),
        "no single copy runs 5 s after the crash"
    );
    // Past the 1 s a crashing copy would last: still the one.
    f.wait(Duration::from_secs(2));
    let running = f.running();
    assert_eq!(running.len(), 1);
    assert!(
        running[0].line.contains("--restarted"),
        "command line: {:?}",
        running[0].line
    );
    assert_eq!(f.seen.len(), 2, "one restart only");
    assert_eq!(f.crash_records(), (1, 1), "{}", f.panic_log());
    if kind == "hang" {
        assert!(
            f.panic_log()
                .contains("window thread hung handling a request")
        );
    }
}

#[test]
fn a_hung_window_thread_leads_to_one_new_process() {
    one_new_process_after("hang");
}

fn normal_exit_after(kind: &str, seconds: u64) {
    let mut f = Family::new(kind);
    let since = Instant::now();
    f.start(&["--crash-test", kind], None);
    assert!(f.watch(Duration::from_secs(35), |f| !f.seen[0].running()));
    assert!(since.elapsed() >= Duration::from_secs(seconds));
    assert!(f.seen[0].child.as_mut().unwrap().wait().unwrap().success());
    assert_eq!(f.crash_records(), (0, 0), "{}", f.panic_log());
    assert_eq!(f.seen.len(), 1);
}

#[test]
fn slow_window_thread_replies_do_not_restart_core() {
    normal_exit_after("slow", 16);
}

#[test]
fn a_nested_loop_answering_sent_messages_keeps_core_alive() {
    normal_exit_after("modal", 18);
}

#[test]
fn panic_leads_to_one_new_process() {
    one_new_process_after("panic");
}

#[test]
fn exception_leads_to_one_new_process() {
    one_new_process_after("exception");
}

/// A copy that always crashes is restarted 3 times, then stays down; a
/// normal start afterwards runs and stays up.
#[test]
fn fourth_crash_in_a_row_stays_down() {
    let mut f = Family::new("fourth");
    f.start(&[], Some("panic"));
    assert!(
        f.watch(Duration::from_secs(60), |f| f.seen.len() >= 4
            && f.running().is_empty()),
        "seen {} copies, {} running",
        f.seen.len(),
        f.running().len()
    );
    f.wait(Duration::from_secs(3));
    assert_eq!(f.seen.len(), 4, "the first copy and 3 restarts");
    assert!(f.running().is_empty());
    assert_eq!(f.crash_records(), (4, 3), "{}", f.panic_log());
    assert!(f.panic_log().contains("not restarted: 3 restarts"));

    f.start(&[], None);
    f.wait(Duration::from_secs(3));
    assert_eq!(f.running().len(), 1, "the normal start runs");
    assert_eq!(f.seen.len(), 5);
}
