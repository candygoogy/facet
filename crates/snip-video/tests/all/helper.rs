//! `facet-video.exe` as Core sees it: its pipe, its answers, its reports to Core's pipe.
//!
//! Each test runs the real program with `SNIP_DATA_DIR` set to a folder of its own (under
//! `target/tmp/snip-video`, Cargo's `CARGO_TARGET_TMPDIR`, removed afterwards), so its pipe and Core's are
//! the test's own; a fake Core listens on Core's pipe and collects the reports.
//!
//! The desktop tests need `pattern.exe` (`cargo build -p snip-e2e --bin pattern`) and the
//! screen: they record the test pattern, never the real desktop.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use snip_ipc::{
    PixelRect, RecState, RecordJob, Reply, Request, Server, Target, VideoProtocol, VideoReply,
    VideoRequest, send_as, session_pipe_name, video_pipe_name,
};
use snip_media::test_programs::{VIDEO_PATTERN_TITLE, windows_of};
use snip_win::test_copy::{KeptApartBy, test_command_with_others};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowRect, IsWindowVisible, SW_MINIMIZE, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowPos, ShowWindow,
};

/// A test's data folder, with a settings file whose recordings folder is inside it.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video"))
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("rec")).unwrap();
        let rec = dir.join("rec").display().to_string().replace('\\', "/");
        std::fs::write(
            dir.join("settings.toml"),
            format!("[recording]\nfolder = \"{rec}\"\nmicrophone = false\n"),
        )
        .unwrap();
        Folder(dir)
    }

    fn rec(&self) -> PathBuf {
        self.0.join("rec")
    }

    fn job(&self, target: Target, countdown: bool) -> RecordJob {
        RecordJob {
            target,
            fps: 60,
            system_sound: true,
            microphone: false,
            pointer: false,
            countdown,
            out_path: self.rec().join("Screen Recording test.mp4"),
            thumbnail_path: self.0.join("notifications").join("t.png"),
            review: false,
            from_start_bar: true,
            bar_reveal_delay_ms: 0,
            quiet_game: false,
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Check the exact helper and the Facet programs beside it before
/// starting anything. An older binary can ignore the test folder.
fn helper_command(program: &Path, folder: &Path) -> Result<Command, String> {
    let mut command = test_command_with_others(program, KeptApartBy::DataFolder)?;
    command
        .arg("record")
        .env("SNIP_DATA_DIR", folder)
        .env("SNIP_NO_SYSTEM_CHANGES", "1");
    Ok(command)
}

#[test]
fn the_recording_test_rejects_an_unisolated_neighbour() {
    // Just the marker bytes. No processes start in this check.
    let folder = Folder::new("programs");
    let program = folder.0.join("facet-video.exe");
    std::fs::write(&program, snip_win::TEST_HOOKS_MARKER).unwrap();
    let command = helper_command(&program, &folder.0).unwrap();
    let value = |name: &str| {
        command
            .get_envs()
            .find(|(k, _)| *k == name)
            .and_then(|(_, v)| v)
    };
    assert_eq!(value("SNIP_DATA_DIR"), Some(folder.0.as_os_str()));
    assert_eq!(
        value("SNIP_NO_SYSTEM_CHANGES"),
        Some(std::ffi::OsStr::new("1"))
    );
    for sibling in ["facet.exe", "facet-ui.exe"] {
        let path = folder.0.join(sibling);
        std::fs::write(&path, b"no test hooks").unwrap();
        let why = helper_command(&program, &folder.0).unwrap_err();
        assert!(why.contains(sibling), "{why}");
        std::fs::write(&path, snip_win::TEST_HOOKS_MARKER).unwrap();
        assert!(helper_command(&program, &folder.0).is_ok());
    }
}

/// The helper's process, killed if a test fails before it exits.
struct Helper(Child);

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Helper {
    fn start(folder: &Folder) -> Helper {
        Helper(
            helper_command(Path::new(env!("CARGO_BIN_EXE_facet-video")), &folder.0)
                .unwrap_or_else(|why| panic!("{why}"))
                .spawn()
                .unwrap(),
        )
    }

    fn exits_within(&mut self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            if self.0.try_wait().unwrap().is_some() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }
}

/// A fake Core on the folder's Core pipe, collecting the helper's reports.
fn fake_core(folder: &Folder) -> (Server, Receiver<RecState>) {
    let (tx, rx) = mpsc::channel();
    let pipe = session_pipe_name(Some(&folder.0)).unwrap();
    let server = Server::listen(&pipe, move |r| {
        if let Request::RecordingState { state } = r {
            let _ = tx.send(state);
        }
        Reply::Ok
    })
    .unwrap();
    (server, rx)
}

/// Sends `r` to the folder's helper, waiting up to 3 s for its pipe to appear.
fn ask(folder: &Folder, r: &VideoRequest) -> VideoReply {
    let pipe = video_pipe_name(&session_pipe_name(Some(&folder.0)).unwrap());
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        match send_as::<VideoProtocol>(&pipe, r, 12_000) {
            Ok(reply) => return reply,
            Err(e) if Instant::now() < end => {
                let _ = e;
                thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("the helper does not answer: {e:?}"),
        }
    }
}

fn some_zone() -> Target {
    let r = PixelRect {
        left: 0,
        top: 0,
        right: 640,
        bottom: 360,
    };
    Target::Zone {
        monitor: PixelRect {
            right: 1920,
            bottom: 1080,
            ..r
        },
        rect: r,
    }
}

/// Offscreen: wrong jobs and commands are refused with their reasons, no window shows, and
/// `Finish` while idle answers and ends the helper.
#[test]
fn the_helper_refuses_wrong_jobs_and_ends_on_finish() {
    let folder = Folder::new("refuse");
    let (_core, reports) = fake_core(&folder);
    let mut helper = Helper::start(&folder);
    let mut bad_fps = folder.job(some_zone(), true);
    bad_fps.fps = 25;
    assert_eq!(
        ask(&folder, &VideoRequest::Start { job: bad_fps }),
        VideoReply::Refused {
            reason: "The frame rate must be 30 or 60".into()
        }
    );
    let mut elsewhere = folder.job(some_zone(), true);
    elsewhere.out_path = folder.0.join("outside.mp4");
    assert_eq!(
        ask(&folder, &VideoRequest::Start { job: elsewhere }),
        VideoReply::Refused {
            reason: "The recording's file is not in the recordings folder".into()
        }
    );
    assert_eq!(
        ask(&folder, &VideoRequest::Stop),
        VideoReply::Refused {
            reason: "No recording is running".into()
        }
    );
    assert_eq!(ask(&folder, &VideoRequest::Finish), VideoReply::Ok);
    // Only a stuck helper takes this long. A busy PC needs a few seconds.
    assert!(helper.exits_within(Duration::from_secs(15)));
    // Nothing started, so nothing was reported.
    assert!(reports.try_recv().is_err());
}

// ---- Desktop: the test pattern on screen ----

struct Pattern(Child);

impl Drop for Pattern {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pattern(args: &[&str]) -> Pattern {
    let exe =
        snip_media::test_programs::test_program("pattern.exe").unwrap_or_else(|e| panic!("{e}"));
    Pattern(Command::new(exe).args(args).spawn().unwrap())
}

/// The full-screen pattern behind, and the video pattern window in front.
fn patterns() -> (Pattern, Pattern, HWND) {
    snip_win::set_dpi_awareness().unwrap();
    let back = pattern(&[]);
    thread::sleep(Duration::from_millis(500));
    let front = pattern(&["--video", "--size", "1280x720"]);
    // By its title: the process also shows the full-screen still pattern and an 8x8 focus
    // window, and whichever comes first in the z-order is not the video window.
    let hwnd = windows_of(front.0.id(), Some(VIDEO_PATTERN_TITLE))
        .first()
        .copied()
        .expect("the pattern window shows");
    thread::sleep(Duration::from_millis(300));
    (back, front, hwnd)
}

/// The visible windows of process `pid` (named `title` if given), waiting up to 5 s.
fn client_zone(hwnd: HWND) -> Target {
    let mut r = RECT::default();
    let mut corner = POINT::default();
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `r`, `corner`, and `info` are valid stack locals for a live test window.
    unsafe {
        GetClientRect(hwnd, &mut r).unwrap();
        let _ = ClientToScreen(hwnd, &mut corner);
        let m = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        assert!(GetMonitorInfoW(m, &mut info).as_bool());
    }
    let m = info.rcMonitor;
    Target::Zone {
        monitor: PixelRect {
            left: m.left,
            top: m.top,
            right: m.right,
            bottom: m.bottom,
        },
        rect: PixelRect {
            left: corner.x,
            top: corner.y,
            right: corner.x + r.right,
            bottom: corner.y + r.bottom,
        },
    }
}

/// Waits up to `limit` for a report matching `want`; the reports seen on the way.
fn wait_for(
    reports: &Receiver<RecState>,
    limit: Duration,
    want: impl Fn(&RecState) -> bool,
) -> Vec<RecState> {
    let end = Instant::now() + limit;
    let mut seen = Vec::new();
    while let Ok(s) = reports.recv_timeout(end.saturating_duration_since(Instant::now())) {
        let done = want(&s);
        seen.push(s);
        if done {
            return seen;
        }
    }
    panic!("not reported within {limit:?}; seen {seen:?}");
}

/// The Recording toolbar's windows that show. The bar has two windows once its width has
/// changed (the second hidden but for a moment while they change over).
fn shown_bars(pid: u32) -> Vec<HWND> {
    windows_of(pid, Some("Recording toolbar"))
        .into_iter()
        .filter(|&h| {
            // SAFETY: plain visibility query on a window handle owned by the helper.
            unsafe { IsWindowVisible(h) }.as_bool()
        })
        .collect()
}

fn rect_of(h: HWND) -> RECT {
    let mut r = RECT::default();
    // SAFETY: `r` is a valid out pointer for a window handle owned by this test.
    unsafe { GetWindowRect(h, &mut r).unwrap() };
    r
}

#[test]
#[ignore = "desktop: records the test pattern; run with --ignored when the user is away"]
fn records_a_zone_with_countdown_border_and_bar_none_of_them_in_the_video() {
    let (_back, _front, hwnd) = patterns();
    let folder = Folder::new("zone");
    let (_core, reports) = fake_core(&folder);
    let mut helper = Helper::start(&folder);
    let job = folder.job(client_zone(hwnd), true);
    let out = job.out_path.clone();
    let reply = ask(&folder, &VideoRequest::Start { job });
    assert_eq!(
        reply,
        VideoReply::State {
            state: RecState::Countdown { seconds_left: 3 }
        }
    );
    let seen = wait_for(&reports, Duration::from_secs(6), |s| {
        matches!(s, RecState::Recording { .. })
    });
    for n in [3, 2, 1] {
        assert!(
            seen.contains(&RecState::Countdown { seconds_left: n }),
            "{seen:?}"
        );
    }
    let pid = helper.0.id();
    assert_eq!(shown_bars(pid).len(), 1);
    assert_eq!(windows_of(pid, Some("Facet recording border")).len(), 1);
    thread::sleep(Duration::from_secs(3));
    let _ = ask(&folder, &VideoRequest::Stop);
    let seen = wait_for(&reports, Duration::from_secs(30), |s| {
        matches!(s, RecState::Finished { .. })
    });
    assert!(seen.contains(&RecState::Finishing), "{seen:?}");
    assert!(helper.exits_within(Duration::from_secs(5)));
    // The `--standby` decision rests on this line: printed before any check on the video,
    // so a failing check still leaves the cold start measured.
    let logs = folder.0.join("logs");
    let cold: Vec<String> = std::fs::read_dir(&logs)
        .map(|d| {
            d.flatten()
                .flat_map(|f| {
                    let text = std::fs::read_to_string(f.path()).unwrap_or_default();
                    text.lines()
                        .filter(|l| l.contains("cold start"))
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .collect()
        })
        .unwrap_or_default();
    for line in &cold {
        eprintln!("{line}");
    }
    assert!(
        !cold.is_empty(),
        "no \"cold start\" line in the helper's logs in {}",
        logs.display()
    );
    let report = snip_media::inspect(&out).unwrap();
    assert_eq!(
        report.coloured_pixels, 0,
        "coloured pixels in the video: the border, the bar, or the still pattern at the video window's corners ({} frames; {report:?})",
        report.frames
    );
    assert!(report.duration > 2 * snip_media::TICKS_PER_SECOND);
}

#[test]
#[ignore = "desktop: records the test pattern window; run with --ignored when the user is away"]
fn border_and_bar_follow_the_recorded_window_and_hide_while_it_is_minimised() {
    let (_back, _front, hwnd) = patterns();
    let folder = Folder::new("window");
    let (_core, reports) = fake_core(&folder);
    let mut helper = Helper::start(&folder);
    let mut b = RECT::default();
    // SAFETY: `b` is a valid out pointer for the live test pattern window.
    unsafe { GetWindowRect(hwnd, &mut b).unwrap() };
    let target = Target::Window {
        hwnd: hwnd.0 as u64,
        bounds: PixelRect {
            left: b.left,
            top: b.top,
            right: b.right,
            bottom: b.bottom,
        },
    };
    let _ = ask(
        &folder,
        &VideoRequest::Start {
            job: folder.job(target, false),
        },
    );
    wait_for(&reports, Duration::from_secs(5), |s| {
        matches!(s, RecState::Recording { .. })
    });
    let pid = helper.0.id();
    let border = windows_of(pid, Some("Facet recording border"))[0];
    // Let the bar's entrance and its change to the time's width end.
    thread::sleep(Duration::from_millis(500));
    let bar = shown_bars(pid)[0];
    let (border0, bar0) = (rect_of(border), rect_of(bar));
    // SAFETY: moves this test's own pattern window.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            b.left + 200,
            b.top,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .unwrap();
    }
    thread::sleep(Duration::from_millis(100));
    assert_eq!(rect_of(border).left, border0.left + 200);
    assert_eq!(rect_of(bar).left, bar0.left + 200);
    // SAFETY: minimises this test's own pattern window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    thread::sleep(Duration::from_millis(300));
    // SAFETY: plain visibility queries on the helper's windows.
    let border_vis = unsafe { IsWindowVisible(border) }.as_bool();
    // SAFETY: plain visibility query on the helper's window.
    let bar_vis = unsafe { IsWindowVisible(bar) }.as_bool();
    assert!(!border_vis);
    assert!(!bar_vis);
    let _ = ask(&folder, &VideoRequest::Stop);
    wait_for(&reports, Duration::from_secs(30), |s| {
        matches!(s, RecState::Finished { .. } | RecState::Failed { .. })
    });
    assert!(helper.exits_within(Duration::from_secs(5)));
}

/// Window mode: the recorded window moved five times during the recording (SetWindowPos,
/// as a user's drag ends). The border and the toolbar follow each move, the recording
/// carries on to a saved clip at the window's size, with a frame for every refresh of the
/// pattern. (The counter can't be read in a window capture: the caption sits where the
/// marks are looked for, so every frame reads 0xFFFFF; the clip's content is not judged.)
#[test]
#[ignore = "desktop: records the test pattern window; run with --ignored when the user is away"]
fn a_window_moved_during_the_recording_keeps_its_video_border_and_bar() {
    let (_back, _front, hwnd) = patterns();
    let folder = Folder::new("window-moved");
    let (_core, reports) = fake_core(&folder);
    let mut helper = Helper::start(&folder);
    let mut b = RECT::default();
    // SAFETY: `b` is a valid out pointer for the live test pattern window.
    unsafe { GetWindowRect(hwnd, &mut b).unwrap() };
    let target = Target::Window {
        hwnd: hwnd.0 as u64,
        bounds: PixelRect {
            left: b.left,
            top: b.top,
            right: b.right,
            bottom: b.bottom,
        },
    };
    let job = folder.job(target, false);
    let out = job.out_path.clone();
    let _ = ask(&folder, &VideoRequest::Start { job });
    wait_for(&reports, Duration::from_secs(5), |s| {
        matches!(s, RecState::Recording { .. })
    });
    let pid = helper.0.id();
    let border = windows_of(pid, Some("Facet recording border"))[0];
    // Let the entrances and the bar's change to the time's width end.
    thread::sleep(Duration::from_millis(1500));
    let bar = shown_bars(pid)[0];
    let (border0, bar0) = (rect_of(border), rect_of(bar));
    let mut moved = Vec::new();
    for step in 1..=5 {
        let (dx, dy) = (step * 60, step * 30);
        // SAFETY: moves this test's own pattern window.
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                b.left + dx,
                b.top + dy,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        thread::sleep(Duration::from_millis(400));
        let (rb, rt) = (rect_of(border), rect_of(bar));
        // SAFETY: plain visibility query on the helper's border window.
        let border_vis = unsafe { IsWindowVisible(border) }.as_bool();
        moved.push((
            (dx, dy),
            (rb.left - border0.left, rb.top - border0.top),
            (rt.left - bar0.left, rt.top - bar0.top),
            border_vis,
        ));
    }
    // Each move: (window moved by, border moved by, toolbar moved by, border shown).
    println!("{moved:?}");
    for (window, border_by, bar_by, shown) in &moved {
        assert!(
            border_by == window && bar_by == window && *shown,
            "{moved:?}"
        );
    }
    thread::sleep(Duration::from_millis(500));
    let _ = ask(&folder, &VideoRequest::Stop);
    let seen = wait_for(&reports, Duration::from_secs(30), |s| {
        matches!(s, RecState::Finished { .. } | RecState::Failed { .. })
    });
    assert!(
        matches!(seen.last(), Some(RecState::Finished { .. })),
        "{seen:?}"
    );
    assert!(helper.exits_within(Duration::from_secs(5)));
    let report = snip_media::inspect(&out).unwrap();
    println!("{report:?}");
    // About 4 s recorded at 60 frames a second, at the window's visible size.
    assert!(report.frames >= 200, "{report:?}");
    let mut f = RECT::default();
    // SAFETY: `f` is a valid out pointer of size `size_of::<RECT>()` for the test window.
    unsafe {
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut f).cast(),
            size_of::<RECT>() as u32,
        );
    }
    let even = |n: i32| (n & !1) as u32;
    assert_eq!(
        (report.size.w, report.size.h),
        (even(f.right - f.left), even(f.bottom - f.top)),
        "{report:?}"
    );
}
