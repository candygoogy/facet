//! The recorder against the test pattern. Every test here records the screen (and the
//! pattern's tone), so all are ignored by default; run them with `--ignored` when nobody is using
//! the screen. Each shows the full-screen pattern on every monitor first and `pattern.exe --video`
//! over it, so no recording ever holds the real desktop. The microphone is always off.
//! Clips and thumbnails go to `target/tmp/snip-video/` (Cargo's `CARGO_TARGET_TMPDIR`) and are deleted.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::PoisonError;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use snip_ipc::{PixelRect, RecordJob, StopReason, Target};
use snip_media::test_programs::{VIDEO_PATTERN_TITLE, pattern_had_no_clock, windows_of};
use snip_media::{
    GraphicsDevice, MediaError, Recorder, RecorderHooks, TICKS_PER_SECOND, Ticks, inspect,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, PostMessageW, WM_CLOSE};

const S: Ticks = TICKS_PER_SECOND;
const FRAME: Ticks = TICKS_PER_SECOND / 60;
/// One AAC packet, 1024 samples at 48 kHz: the sound track's length is a whole number of them.
const AAC_PACKET: Ticks = 1024 * TICKS_PER_SECOND / 48_000;

use crate::DESKTOP;

/// A started `pattern.exe`, ended on drop.
struct Pattern(Child);

impl Drop for Pattern {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pattern_exe() -> PathBuf {
    snip_media::test_programs::test_program("pattern.exe").unwrap_or_else(|e| panic!("{e}"))
}

fn start(args: &[&str]) -> Pattern {
    Pattern(Command::new(pattern_exe()).args(args).spawn().unwrap())
}

/// The full-screen pattern, then the 1280x720 video pattern window over it, and that window.
fn patterns() -> (Pattern, Pattern, HWND) {
    patterns_with(&[])
}

/// [`patterns`], the video pattern started with `extra` arguments too.
fn patterns_with(extra: &[&str]) -> (Pattern, Pattern, HWND) {
    snip_win::set_dpi_awareness().unwrap();
    let back = start(&[]);
    thread::sleep(Duration::from_millis(500));
    let front = start(&[&["--video", "--size", "1280x720"], extra].concat());
    let hwnd = window_of(front.0.id());
    thread::sleep(Duration::from_millis(300));
    (back, front, hwnd)
}

/// The video pattern window of `pid`, by its title: the process also shows the full-screen
/// still pattern and a focus window, and the first in the z-order may be either.
fn window_of(pid: u32) -> HWND {
    windows_of(pid, Some(VIDEO_PATTERN_TITLE))
        .first()
        .copied()
        .expect("the pattern window shows")
}

fn window_target(hwnd: HWND) -> Target {
    let info = snip_capture::window_snapshot()
        .into_iter()
        .find(|w| w.id == hwnd.0 as u64)
        .unwrap();
    Target::Window {
        hwnd: hwnd.0 as u64,
        bounds: info.bounds.into(),
    }
}

/// The window's client area (1280x720) on its monitor.
fn client_zone(hwnd: HWND) -> Target {
    let mut r = RECT::default();
    let mut corner = POINT::default();
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: plain queries on a live window with valid out pointers.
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

/// A clip and thumbnail path in the scratch folder, deleted (with the remux's temporaries)
/// when dropped.
struct Files {
    clip: PathBuf,
    thumbnail: PathBuf,
}

impl Files {
    fn new(name: &str) -> Files {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video"));
        std::fs::create_dir_all(dir).unwrap();
        let pid = std::process::id();
        let f = Files {
            clip: dir.join(format!("{name}-{pid}.mp4")),
            thumbnail: dir.join(format!("{name}-{pid}.png")),
        };
        f.clean();
        f
    }

    fn clean(&self) {
        let _ = std::fs::remove_file(&self.clip);
        let _ = std::fs::remove_file(&self.thumbnail);
        let _ = std::fs::remove_file(self.clip.with_extension("log"));
        let name = self
            .clip
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for e in std::fs::read_dir(self.clip.parent().unwrap())
            .unwrap()
            .flatten()
        {
            if e.file_name()
                .to_string_lossy()
                .starts_with(&format!("~{name}."))
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        self.clean();
    }
}

fn job(target: Target, files: &Files) -> RecordJob {
    RecordJob {
        target,
        fps: 60,
        system_sound: true,
        microphone: false,
        pointer: false,
        countdown: false,
        out_path: files.clip.clone(),
        thumbnail_path: files.thumbnail.clone(),
        review: false,
        from_start_bar: true,
        bar_reveal_delay_ms: 0,
        quiet_game: false,
    }
}

fn near(a: Ticks, b: Ticks, within: Ticks) -> bool {
    (a - b).abs() <= within
}

/// A frame number the pattern showed for its full time must be in the clip. On a display
/// without a refresh clock (a virtual one) nobody can tell how long a frame was shown: there
/// the missing numbers are printed as `NOT JUDGED` (shown for a passing run too:
/// `.config/nextest.toml`) and everything else is still checked.
#[test]
#[ignore = "desktop: records the test pattern; run with --ignored when the user is away"]
fn five_seconds_of_a_zone() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let files = Files::new("rec-five");
    let log = files.clip.with_extension("log");
    let (_back, _front, hwnd) = patterns_with(&["--log", log.to_str().unwrap()]);
    let g = GraphicsDevice::new().unwrap();
    let armed = Recorder::prepare(
        &job(client_zone(hwnd), &files),
        &g,
        RecorderHooks::default(),
    )
    .unwrap();
    let rec = armed.start(|r| panic!("stopped by itself: {r:?}"));
    thread::sleep(Duration::from_secs(5));
    let summary = rec.stop().unwrap();
    println!("{summary:?}");
    let r = inspect(&summary.path).unwrap();
    println!("{r:?}");
    let pattern_log = std::fs::read_to_string(&log).unwrap();
    // The last picture may start right at Stop and lasts a frame; the sound is filled up to
    // its end and then to a whole packet (5.0346 s for a Stop at 5.0001 s).
    assert!(
        near(summary.duration, 5 * S, 2 * FRAME),
        "recorded {}",
        summary.duration
    );
    assert!(
        (summary.duration - FRAME..=summary.duration + FRAME + AAC_PACKET).contains(&r.duration),
        "duration {} of a recording of {}",
        r.duration,
        summary.duration
    );
    // The pattern moves every frame, so frame 0 is at most a pattern frame older than the
    // start (the newest frame before it) or just after it; an older one would be the
    // capture pool's stale backlog from the encoder's set-up.
    let ms = TICKS_PER_SECOND / 1000;
    assert!(
        summary
            .first_frame_at
            .is_some_and(|t| (-25 * ms..=50 * ms).contains(&t)),
        "frame 0 captured {:?} ticks from the start (want -25 to +50 ms)",
        summary.first_frame_at
    );
    let gaps = format!(
        "{} counter gaps (first counter {:?}, last {:?}, {} frames, {} dropped by the writer)",
        r.counter_gaps, r.first_counter, r.last_counter, r.frames, summary.frames_dropped
    );
    if pattern_had_no_clock(&pattern_log) {
        println!(
            "NOT JUDGED: {gaps}. This display gives no refresh clock, so they may be the pattern's own; run the test on a real screen."
        );
        assert_eq!(summary.frames_dropped, 0, "{gaps}");
    } else {
        assert!(r.counter_gaps <= 1, "{gaps}");
    }
    assert!(r.has_audio);
    assert!(
        r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
        "A/V offset {:?} ms",
        r.worst_av_offset_ms
    );
    assert!(!r.fragmented);
    assert_eq!(
        r.coloured_pixels, 0,
        "coloured pixels from the still pattern behind the video window (rounded corners?)"
    );
    assert!(summary.thumbnail.as_ref().is_some_and(|t| t.exists()));
}

#[test]
#[ignore = "desktop: records the test pattern; run with --ignored when the user is away"]
fn a_pause_from_second_two_to_four_is_left_out() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let files = Files::new("rec-pause");
    let g = GraphicsDevice::new().unwrap();
    let armed = Recorder::prepare(
        &job(client_zone(hwnd), &files),
        &g,
        RecorderHooks::default(),
    )
    .unwrap();
    let mut rec = armed.start(|r| panic!("stopped by itself: {r:?}"));
    thread::sleep(Duration::from_secs(2));
    rec.pause();
    let boundary = rec.elapsed();
    // Resume just after a paused snapshot, well inside the 500 ms throttle.
    thread::sleep(Duration::from_millis(2110));
    rec.resume();
    thread::sleep(Duration::from_secs(2));
    let summary = rec.stop().unwrap();
    let r = inspect(&summary.path).unwrap();
    println!("{r:?}");
    assert!(
        near(r.duration, 4 * S, 2 * FRAME),
        "duration {}",
        r.duration
    );
    // Duration alone would miss the last pre-pause picture held on screen.
    let before = r
        .marks
        .0
        .iter()
        .rev()
        .find_map(|&(at, n)| (at < boundary).then_some(n).flatten())
        .unwrap();
    let (after, counter) = r
        .marks
        .0
        .iter()
        .find_map(|&(at, n)| {
            n.filter(|&v| at >= boundary && v > before + 1)
                .map(|v| (at, v))
        })
        .expect("a new pattern counter after resume");
    println!(
        "resume gap {} ms, counter {before} to {counter}",
        (after - boundary) / (S / 1000)
    );
    assert!(
        after - boundary < S / 4,
        "post-resume picture held too long"
    );
    assert!(r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0));
}

#[test]
#[ignore = "desktop: records the test pattern; run with --ignored when the user is away"]
fn a_stop_after_200_ms_is_too_short_and_leaves_no_file() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let files = Files::new("rec-short");
    let g = GraphicsDevice::new().unwrap();
    let armed = Recorder::prepare(
        &job(client_zone(hwnd), &files),
        &g,
        RecorderHooks::default(),
    )
    .unwrap();
    let rec = armed.start(|_| {});
    thread::sleep(Duration::from_millis(200));
    assert!(matches!(rec.stop(), Err(MediaError::TooShort)));
    assert!(!files.clip.exists());
}

#[test]
#[ignore = "desktop: records the test pattern; run with --ignored when the user is away"]
fn discard_leaves_no_file() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let files = Files::new("rec-discard");
    let g = GraphicsDevice::new().unwrap();
    let armed = Recorder::prepare(
        &job(client_zone(hwnd), &files),
        &g,
        RecorderHooks::default(),
    )
    .unwrap();
    let rec = armed.start(|_| {});
    thread::sleep(Duration::from_secs(1));
    rec.discard();
    assert!(!files.clip.exists());
}

#[test]
#[ignore = "desktop: records the test pattern; run with --ignored when the user is away"]
fn low_free_space_stops_with_disk_full_and_the_file_plays() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let files = Files::new("rec-diskfull");
    let g = GraphicsDevice::new().unwrap();
    let hooks = RecorderHooks {
        free_bytes: Box::new(|_| 100 * 1024 * 1024),
        endpoints: None,
    };
    let armed = Recorder::prepare(&job(client_zone(hwnd), &files), &g, hooks).unwrap();
    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    let rec = armed.start(move |r| {
        let _ = tx.send(r);
    });
    let reason = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    println!("stopped by itself after {:?}", started.elapsed());
    assert_eq!(reason, StopReason::DiskFull);
    let summary = rec.stop().unwrap();
    let r = inspect(&summary.path).unwrap();
    assert!(r.frames > 0 && r.duration > 0);
}

#[test]
#[ignore = "desktop: records the test pattern; run with --ignored when the user is away"]
fn closing_the_recorded_window_stops_with_target_closed_and_the_file_plays() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let files = Files::new("rec-closed");
    let g = GraphicsDevice::new().unwrap();
    let armed = Recorder::prepare(
        &job(window_target(hwnd), &files),
        &g,
        RecorderHooks::default(),
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    let rec = armed.start(move |r| {
        let _ = tx.send(r);
    });
    thread::sleep(Duration::from_secs(2));
    // SAFETY: posting to a window of the pattern process; a stale handle only fails.
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
    let reason = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(reason, StopReason::TargetClosed);
    let summary = rec.stop().unwrap();
    let r = inspect(&summary.path).unwrap();
    assert!(r.frames > 0 && r.duration >= S);
}

#[test]
#[ignore = "desktop: records the test pattern; run with --ignored when the user is away"]
fn prepared_during_the_countdown_the_first_frame_is_at_the_start() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let files = Files::new("rec-prepare");
    let g = GraphicsDevice::new().unwrap();
    let t0 = Instant::now();
    let armed = Recorder::prepare(
        &job(client_zone(hwnd), &files),
        &g,
        RecorderHooks::default(),
    )
    .unwrap();
    println!("prepare took {:?}", t0.elapsed());
    thread::sleep(Duration::from_secs(3));
    let rec = armed.start(|r| panic!("stopped by itself: {r:?}"));
    thread::sleep(Duration::from_secs(1));
    let summary = rec.stop().unwrap();
    println!(
        "first frame at {:?} ticks from the start",
        summary.first_frame_at
    );
    assert!(
        summary
            .first_frame_at
            .is_some_and(|t| t.abs() <= 50 * TICKS_PER_SECOND / 1000)
    );
}
