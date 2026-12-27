//! facet-ui.exe as a program: the main window opens on Settings, a second
//! launch brings it forward instead of opening another, and closing it ends the program.
//!
//! The copies get a data folder of their own under cargo's target folder (`SNIP_DATA_DIR`):
//! their settings file, pipe and single instance are the test's, never the user's. Only the
//! windows of the processes the test started are looked at.

// A test program: unwrapping is how it reports failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use snip_win::test_copy::{KeptApartBy, test_command, test_command_with_others};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::BOOL;

const EXE: &str = env!("CARGO_BIN_EXE_facet-ui");
const TITLE: &str = "Facet Settings";
const POLL: Duration = Duration::from_millis(50);
const WAIT: Duration = Duration::from_secs(2);

/// A data folder of the test's own, with a settings file in it.
fn data_dir(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("snip-ui-start-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("settings.toml"),
        "# test settings\n[general]\nonline = \"off\"\n",
    )
    .unwrap();
    dir
}

fn start(dir: &Path, args: &[&str]) -> Child {
    // With the facet.exe beside it, which the settings window may start.
    test_command_with_others(Path::new(EXE), KeptApartBy::DataFolder)
        .unwrap_or_else(|why| panic!("{why}"))
        .args(args)
        .env("SNIP_DATA_DIR", dir)
        // The settings window starts a Core when none answers; it inherits these, so it
        // never changes a Windows setting.
        .env("SNIP_NO_SYSTEM_CHANGES", "1")
        .env_remove("SNIP_UI_MEASURE")
        // These tests check that the program ends with its windows: no idle stay after.
        .env("SNIP_UI_LINGER_MS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// The visible top-level windows titled `title` of the processes `pids`.
fn windows_of(pids: &[u32], title: &str) -> Vec<isize> {
    struct Search<'a> {
        pids: &'a [u32],
        title: &'a str,
        found: Vec<isize>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` is the `Search` passed to EnumWindows below, alive for the call.
        let search = unsafe { &mut *(lparam.0 as *mut Search) };
        let mut pid = 0u32;
        let mut text = [0u16; 128];
        // SAFETY: `hwnd` comes from EnumWindows; `pid` and `text` are live locals.
        let (visible, len) = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            (
                IsWindowVisible(hwnd).as_bool(),
                GetWindowTextW(hwnd, &mut text),
            )
        };
        let len = usize::try_from(len).unwrap_or(0);
        if visible
            && search.pids.contains(&pid)
            && String::from_utf16_lossy(&text[..len]) == search.title
        {
            search.found.push(hwnd.0 as isize);
        }
        BOOL::from(true)
    }
    let mut search = Search {
        pids,
        title,
        found: Vec::new(),
    };
    // SAFETY: `search` outlives the call, and `each` only uses it during the call.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM((&raw mut search) as isize));
    }
    search.found
}

/// Waits up to [`WAIT`] for `done`.
fn within_wait(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + WAIT;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(POLL);
    }
}

fn ended(child: &mut Child) -> bool {
    matches!(child.try_wait(), Ok(Some(_)))
}

/// Quits the Core the settings window may have started for `dir` and deletes the folder when
/// dropped, so a failed test leaves no program running either. Made before the copies'
/// [`KillOnDrop`], so they end first and start no other Core.
struct TestFolder(PathBuf);

impl Drop for TestFolder {
    fn drop(&mut self) {
        quit_core(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn quit_core(dir: &Path) {
    let core = Path::new(EXE).with_file_name("facet.exe");
    // Missing, or one that would ask the user's own Core to quit: left alone.
    if let Ok(mut quit) = test_command(&core, KeptApartBy::DataFolder) {
        let _ = quit
            .arg("quit")
            .env("SNIP_DATA_DIR", dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Ends a copy still running when the test fails, so no window is left on the screen.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if !ended(&mut self.0) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[test]
#[ignore = "desktop: shows a window; run with --ignored when the user is away"]
fn settings_window_opens_once_and_closing_it_ends_the_program() {
    let folder = TestFolder(data_dir("settings"));
    let dir = &folder.0;
    let mut first = KillOnDrop(start(dir, &["settings"]));
    let pid = first.0.id();

    assert!(
        within_wait(|| windows_of(&[pid], TITLE).len() == 1),
        "a window titled {TITLE:?} within 2 s"
    );
    let hwnd = windows_of(&[pid], TITLE)[0];
    assert_eq!(
        snip_win::backdrop_type(hwnd),
        Some(snip_win::MICA_ALT_BACKDROP),
        "Mica Alt behind the window"
    );

    // A second launch hands its words to the first copy and ends; no second window.
    let mut second = KillOnDrop(start(dir, &["settings"]));
    let second_pid = second.0.id();
    assert!(
        within_wait(|| ended(&mut second.0)),
        "the second launch ends"
    );
    assert!(second.0.wait().unwrap().success());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(windows_of(&[pid, second_pid], TITLE), vec![hwnd]);
    assert!(!ended(&mut first.0), "the first copy still runs");

    // Closing the window ends the program.
    // SAFETY: posting to a window handle is safe even if the window is gone meanwhile.
    unsafe {
        PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
    }
    assert!(
        within_wait(|| ended(&mut first.0)),
        "the program ends within 2 s of its window closing"
    );
    assert!(first.0.wait().unwrap().success());
}

/// The soak's case: home, then settings through a second launch, which turns
/// the same window to Settings; closing it ends the program by itself. Its check of the
/// program's end was fooled by a handle to the ended process; this one waits on the process
/// itself.
#[test]
#[ignore = "desktop: shows a window; run with --ignored when the user is away"]
fn closing_home_and_settings_ends_the_program() {
    let folder = TestFolder(data_dir("home-settings"));
    let dir = &folder.0;
    let mut first = KillOnDrop(start(dir, &["home"]));
    let pid = first.0.id();
    assert!(
        within_wait(|| windows_of(&[pid], "Facet").len() == 1),
        "the home window within 2 s"
    );
    let home = windows_of(&[pid], "Facet")[0];
    let mut second = KillOnDrop(start(dir, &["settings"]));
    assert!(
        within_wait(|| ended(&mut second.0)),
        "the second launch ends"
    );
    assert!(
        within_wait(|| windows_of(&[pid], TITLE) == vec![home]),
        "the same window turned to Settings within 2 s"
    );
    assert!(windows_of(&[pid], "Facet").is_empty(), "no second window");
    // SAFETY: posting to a window handle is safe even if the window is gone meanwhile.
    unsafe {
        PostMessageW(Some(HWND(home as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
    }
    assert!(
        within_wait(|| ended(&mut first.0)),
        "the program ends within 2 s of its window closing"
    );
    assert!(first.0.wait().unwrap().success());
}
