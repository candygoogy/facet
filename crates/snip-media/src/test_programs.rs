//! Where the test programs are, and their windows, for the desktop tests of any crate.
//!
//! `snip-e2e`'s programs (`pattern.exe`) are built into `target/<profile>/`. A test binary
//! sits in `target/<profile>/deps/` (older cargo) or `target/<profile>/build/<crate>/<hash>/out/`
//! (cargo 1.100), so the program is found from the profile folder above the test, not from a
//! fixed number of steps up.
//!
//! `pattern.exe --video --size` shows three windows (the full-screen still pattern, an 8x8
//! focus window and the video window), so a test finds the video window by its title,
//! [`VIDEO_PATTERN_TITLE`], with [`windows_of`]; never as the process's first window.

#![allow(unsafe_code)]

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::BOOL;

/// The title of the window `pattern.exe --video --size WxH` shows.
pub const VIDEO_PATTERN_TITLE: &str = "Facet video pattern";

/// The line `pattern.exe --video --log` writes once the display turns out to give no refresh
/// clock (its frame statistics count presents, but no refresh): the pattern can't tell then
/// whether its frames came evenly. A virtual display does this.
pub const NO_REFRESH_CLOCK: &str = "no refresh clock";

/// Whether the pattern that wrote `log` had no refresh clock to judge its own frames by, so
/// that frame numbers missing from a recording of it say nothing about the recorder. A log
/// with a measured refresh rate, or without either line, is not excused.
pub fn pattern_had_no_clock(log: &str) -> bool {
    log.lines().any(|l| l == NO_REFRESH_CLOCK) && !log.lines().any(|l| l.starts_with("refresh "))
}

/// The top-level windows of process `pid` titled `title` (shown or not), or with no title
/// every shown one, in z-order. Waits up to 5 s for at least one; empty if none came.
pub fn windows_of(pid: u32, title: Option<&str>) -> Vec<HWND> {
    struct Search {
        pid: u32,
        title: Option<String>,
        found: Vec<isize>,
    }
    unsafe extern "system" fn each(h: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `&mut Search` passed below, alive during the enumeration.
        let s = unsafe { &mut *(data.0 as *mut Search) };
        let mut owner = 0u32;
        // SAFETY: a plain query on a window handle Windows gave, with a valid out pointer.
        unsafe { GetWindowThreadProcessId(h, Some(&mut owner)) };
        if owner != s.pid {
            return BOOL(1);
        }
        let keep = match &s.title {
            // SAFETY: a plain query on a window handle Windows gave.
            None => unsafe { IsWindowVisible(h) }.as_bool(),
            Some(want) => {
                let mut buf = [0u16; 128];
                // SAFETY: the buffer is valid for its length during the call.
                let n = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
                String::from_utf16_lossy(&buf[..n.min(buf.len())]) == *want
            }
        };
        if keep {
            s.found.push(h.0 as isize);
        }
        BOOL(1)
    }
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let mut s = Search {
            pid,
            title: title.map(str::to_owned),
            found: Vec::new(),
        };
        // SAFETY: the callback only touches `s`, which outlives the enumeration.
        let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut s as isize)) };
        if !s.found.is_empty() || Instant::now() > end {
            return s.found.into_iter().map(|h| HWND(h as *mut _)).collect();
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// The program `name` (as `pattern.exe`) in the profile folder above this test binary, or
/// why not: the error names the path tried.
pub fn test_program(name: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let Some(profile) = profile_dir(&exe) else {
        return Err(format!(
            "{name}: no `debug` or `release` folder above the test binary {}",
            exe.display()
        ));
    };
    let path = profile.join(name);
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!(
            "{name} not found at {} (test binary {}); build it first with \
             `cargo build -p snip-e2e --bins` in the same profile",
            path.display(),
            exe.display()
        ))
    }
}

/// The nearest folder above `exe` named `debug` or `release`: the profile folder.
fn profile_dir(exe: &Path) -> Option<&Path> {
    exe.ancestors().skip(1).find(|d| {
        d.file_name()
            .is_some_and(|n| n == "debug" || n == "release")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_display_without_a_clock_excuses_missing_frames() {
        assert!(pattern_had_no_clock(
            "no refresh clock\ntone 5\nstripe 0 7\n"
        ));
        assert!(!pattern_had_no_clock("settled 2.60\nrefresh 239.9\n"));
        assert!(!pattern_had_no_clock("no refresh clock\nrefresh 239.9\n"));
        assert!(!pattern_had_no_clock(""), "a log that says nothing");
    }

    #[test]
    fn the_profile_folder_is_found_from_both_test_layouts() {
        let target = Path::new("D:/w/snip/target");
        for exe in [
            "D:/w/snip/target/debug/deps/recorder-5bb62d0763d1bebb.exe",
            "D:/w/snip/target/debug/build/snip-media/5bb62d0763d1bebb/out/recorder-5bb62d0763d1bebb.exe",
        ] {
            assert_eq!(
                profile_dir(Path::new(exe)),
                Some(target.join("debug").as_path())
            );
        }
        assert_eq!(
            profile_dir(Path::new(
                "D:/release/snip/target/release/build/snip-video/0a/out/helper-0a.exe"
            )),
            Some(Path::new("D:/release/snip/target/release")),
            "the nearest profile folder wins"
        );
        assert_eq!(profile_dir(Path::new("D:/w/tools/helper.exe")), None);
    }
}
