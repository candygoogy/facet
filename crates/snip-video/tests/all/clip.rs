//! The clip window, in this test's own process: a clip of the test pattern's marks (frame
//! `n` holding counter `n`) made with `write_pattern_clip` in the scratch folder, opened in
//! a `ClipWindow` on this thread, whose messages the test pumps.
//!
//! The desktop tests need the full-screen test pattern (`pattern.exe`) behind the window.
//! The media tests need no screen.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use snip_geometry::{Point, Size};
use snip_media::{
    GraphicsDevice, MediaError, TrimRange, clip_is_fragmented, counter_at, frame_count, inspect,
    texture_counter, time_of, write_pattern_clip,
};
use snip_render::{ControlId, Renderer};
use snip_video::clip_window::{
    ClipWindow, DeleteEnd, GifSeams, clip_title, delete_for_good, load_clip, run_trim, trimmed_path,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    SendInput, VIRTUAL_KEY, VK_CONTROL, VK_RETURN, VK_RIGHT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetForegroundWindow, GetWindowTextW, MSG, PM_REMOVE, PeekMessageW,
    PostMessageW, TranslateMessage, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
};

const FPS: u8 = 60;
const SIZE: Size = Size { w: 960, h: 540 };

/// A clip in the scratch folder, deleted (with any remux temporaries) when dropped.
struct Clip(PathBuf);

impl Clip {
    fn new(name: &str, seconds: u64, device: &GraphicsDevice) -> Clip {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video"));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("clip-{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        write_pattern_clip(&path, SIZE, FPS, seconds * u64::from(FPS), device).unwrap();
        Clip(path)
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let name = self.0.file_name().unwrap().to_string_lossy().into_owned();
        for e in std::fs::read_dir(self.0.parent().unwrap())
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

/// A fragmented clip (a crash's leftover) is remuxed before the player opens it, and then
/// shows its first frame: frame 0.
#[test]
#[ignore = "media: needs the GPU's video engine. Run `cargo test -p snip-video --test all clip::a_fragmented_clip_is_remuxed_before_it_plays -- --ignored --exact`"]
fn a_fragmented_clip_is_remuxed_before_it_plays() {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("fragmented", 2, &device);
    assert!(clip_is_fragmented(&clip.0).unwrap());
    let remuxed = std::cell::Cell::new(false);
    let opened = Instant::now();
    let mut player = load_clip(&clip.0, device.device(), &|| remuxed.set(true), &|| false).unwrap();
    assert!(remuxed.get());
    assert!(!clip_is_fragmented(&clip.0).unwrap());
    let first = loop {
        if let Some(t) = player.frame() {
            break t.clone();
        }
        assert!(opened.elapsed() < Duration::from_secs(10), "no first frame");
        std::thread::sleep(Duration::from_millis(1));
    };
    eprintln!("remux, open and first frame: {:?}", opened.elapsed());
    assert_eq!(texture_counter(device.device(), &first), Some(0));
    assert!(!player.is_playing());
}

/// Pumps this thread's messages and turns the window until `done` or `limit`.
fn run_until(w: &ClipWindow, limit: Duration, done: impl Fn(&ClipWindow) -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live MSG; this thread's messages only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: a message just taken from this thread's queue.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let now = Instant::now();
        w.turn(now);
        if w.needs_frame(now) {
            w.frame(now);
        }
        if done(w) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

fn title_of(hwnd: isize) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: our window; the buffer is a live local.
    let n = unsafe { GetWindowTextW(HWND(hwnd as *mut _), &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0)])
}

fn key(w: &ClipWindow, vk: u16) {
    // SAFETY: our window; a plain key message.
    unsafe {
        PostMessageW(
            Some(HWND(w.hwnd() as *mut _)),
            WM_KEYDOWN,
            WPARAM(usize::from(vk)),
            LPARAM(1),
        )
    }
    .unwrap();
}

/// The player's and the window's log lines (debug and up) in this test's output, shown when
/// it fails.
fn log_to_test() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_test_writer()
        .try_init();
}

fn window_on(clip: &Clip) -> (ClipWindow, Instant) {
    let device = GraphicsDevice::new().unwrap();
    let renderer = Rc::new(Renderer::with_device(device.device()).unwrap());
    let opened = Instant::now();
    let w = ClipWindow::open(renderer, clip.0.clone(), Arc::new(|| {})).unwrap();
    (w, opened)
}

/// The 10 s clip opens in a window titled "<name> - Facet" within 500 ms, paused on frame 0;
/// Space plays and pauses, Right shows exactly the next frame, M mutes.
#[test]
#[ignore = "desktop: shows a window over the test pattern. When the user is away, run `cargo test -p snip-video --test all clip::the_clip_window_opens_plays_steps_and_mutes -- --ignored --exact`"]
fn the_clip_window_opens_plays_steps_and_mutes() {
    log_to_test();
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("window", 10, &device);
    snip_media::remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    let (w, opened) = window_on(&clip);
    let title = clip_title(&clip.0);
    assert!(run_until(&w, Duration::from_millis(500), |w| {
        w.shown_counter().is_some() && title_of(w.hwnd()) == title
    }));
    eprintln!("open to first frame shown: {:?}", opened.elapsed());
    assert_eq!(w.shown_counter(), Some(0));
    assert!(!w.is_playing());

    key(&w, VK_SPACE.0);
    assert!(run_until(
        &w,
        Duration::from_secs(1),
        ClipWindow::is_playing
    ));
    run_until(&w, Duration::from_millis(500), |_| false);
    key(&w, VK_SPACE.0);
    assert!(run_until(&w, Duration::from_secs(1), |w| !w.is_playing()));
    run_until(&w, Duration::from_millis(200), |_| false);

    let before = w.shown_counter().unwrap();
    // Paused, the playhead stands on the frame on screen.
    assert_eq!(
        w.position_frame(),
        before,
        "paused: playhead {} but frame {before} on screen",
        w.position_frame()
    );
    key(&w, VK_RIGHT.0);
    let stepped = run_until(&w, Duration::from_secs(2), |w| {
        w.shown_counter() == Some(before + 1)
    });
    assert!(
        stepped,
        "Right from frame {before}: frame {:?} on screen, playhead {} (want {})",
        w.shown_counter(),
        w.position_frame(),
        before + 1
    );
    assert_eq!(w.position_frame(), before + 1);

    key(&w, u16::from(b'M'));
    assert!(run_until(&w, Duration::from_secs(1), ClipWindow::is_muted));
}

/// Graphics card resets: the clip window makes its renderer's device again and
/// opens the player on it at the frame it was on, paused as it was.
#[test]
#[ignore = "desktop: shows a window over the test pattern. When the user is away, run `cargo test -p snip-video --test all clip::the_clip_window_recovers_from_a_graphics_reset_on_its_frame -- --ignored --exact`"]
fn the_clip_window_recovers_from_a_graphics_reset_on_its_frame() {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("reset", 2, &device);
    snip_media::remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    let renderer = Rc::new(Renderer::with_device(device.device()).unwrap());
    let w = ClipWindow::open(Rc::clone(&renderer), clip.0.clone(), Arc::new(|| {})).unwrap();
    assert!(run_until(&w, Duration::from_secs(2), |w| w.shown_counter() == Some(0)));
    key(&w, VK_RIGHT.0);
    key(&w, VK_RIGHT.0);
    assert!(run_until(&w, Duration::from_secs(2), |w| w.shown_counter() == Some(2)));

    renderer.simulate_device_lost();
    // The next repaint (a step to frame 3) finds the device lost.
    key(&w, VK_RIGHT.0);
    assert!(
        run_until(&w, Duration::from_secs(3), |w| {
            renderer.generation() == 1 && w.shown_counter() == Some(3)
        }),
        "after the reset: generation {}, frame {:?}",
        renderer.generation(),
        w.shown_counter()
    );
    assert!(!renderer.device_lost());
    assert_eq!(w.position_frame(), 3);
    assert!(!w.is_playing());
}

fn press(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Ctrl+C puts the clip's file, one path, on the clipboard.
#[test]
#[ignore = "desktop: sends Ctrl+C to the clip window and uses the clipboard. When the user is away, run `cargo test -p snip-video --test all clip::ctrl_c_puts_the_file_on_the_clipboard -- --ignored --exact`"]
fn ctrl_c_puts_the_file_on_the_clipboard() {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("copy", 2, &device);
    snip_media::remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    let (w, _) = window_on(&clip);
    assert!(run_until(&w, Duration::from_secs(2), |w| w
        .shown_counter()
        .is_some()));
    ctrl_key(&w, b'C');
    let copied = run_until(&w, Duration::from_secs(3), |_| {
        snip_output::read_files().is_some_and(|(files, _)| files == [clip.0.clone()])
    });
    assert!(copied, "{:?}", snip_output::read_files());
}

/// The trim job as the window runs it: frames 30 to 89 of a 2 s clip into
/// "<name> (trimmed).mp4" beside it, the percent told rising to 100; a second trim of the
/// same clip numbers its name; a trim cancelled at its first percent leaves no file and
/// no temporary.
#[test]
#[ignore = "media: encodes video. Run `cargo test -p snip-video --test all clip::the_trim_job_writes_a_trimmed_copy_beside_the_original -- --ignored --exact`"]
fn the_trim_job_writes_a_trimmed_copy_beside_the_original() {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("trimjob", 2, &device);
    snip_media::remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    let range = TrimRange {
        first: 30,
        last: 89,
    };
    let name = clip.0.file_stem().unwrap().to_string_lossy().into_owned();
    let told = Mutex::new(Vec::new());
    let started = Instant::now();
    let dst = Clip(
        run_trim(&clip.0, range, &AtomicBool::new(false), &|p| {
            told.lock().unwrap().push(p)
        })
        .unwrap(),
    );
    eprintln!("trim of 60 frames: {:?}", started.elapsed());
    assert_eq!(
        dst.0,
        clip.0.with_file_name(format!("{name} (trimmed).mp4"))
    );
    let told = told.into_inner().unwrap();
    assert!(told.windows(2).all(|w| w[0] < w[1]), "{told:?}");
    assert_eq!(told.last(), Some(&100));
    // Exact to the frame: the copy's first frame is frame 30, its last frame 89.
    assert_eq!(counter_at(&dst.0, 0).unwrap(), Some(30));
    let report = inspect(&dst.0).unwrap();
    assert_eq!(frame_count(report.duration, FPS), 60, "{report:?}");
    assert_eq!(counter_at(&dst.0, time_of(59, FPS)).unwrap(), Some(89));
    assert!(clip.0.exists(), "the original stays");

    // The name is taken now: the next copy is numbered.
    let second = Clip(run_trim(&clip.0, range, &AtomicBool::new(false), &|_| {}).unwrap());
    assert_eq!(
        second.0,
        clip.0.with_file_name(format!("{name} (trimmed) (2).mp4"))
    );
    // Cancelled at its first percent: no third copy, no temporary.
    let cancel = AtomicBool::new(false);
    let r = run_trim(&clip.0, range, &cancel, &|_| {
        cancel.store(true, Ordering::Relaxed)
    });
    assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
    let dir = clip.0.parent().unwrap();
    let left: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("(trimmed) (3)") || (n.starts_with('~') && n.contains("(trimmed)")))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

fn mouse(w: &ClipWindow, msg: u32, p: Point, down: bool) {
    let lp = ((p.y as u16 as isize) << 16) | (p.x as u16 as isize);
    // MK_LBUTTON: the left button is down.
    let wp = if down { 0x0001 } else { 0 };
    // SAFETY: our window; a plain mouse message.
    unsafe { PostMessageW(Some(HWND(w.hwnd() as *mut _)), msg, WPARAM(wp), LPARAM(lp)) }.unwrap();
}

/// Ctrl+E turns trim mode on; the start handle dragged to frame 137 shows frame 137; Enter
/// writes the "(trimmed)" copy beside the clip and the window shows it, titled for it,
/// starting with frame 137.
#[test]
#[ignore = "desktop: shows a window over the test pattern and sends keys. When the user is away, run `cargo test -p snip-video --test all clip::trim_mode_drags_a_handle_and_applies -- --ignored --exact`"]
fn trim_mode_drags_a_handle_and_applies() {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("trim", 10, &device);
    snip_media::remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    let (w, _) = window_on(&clip);
    assert!(run_until(&w, Duration::from_secs(2), |w| w
        .shown_counter()
        .is_some()));
    ctrl_key(&w, b'E');
    assert!(run_until(
        &w,
        Duration::from_secs(2),
        ClipWindow::is_trimming
    ));

    let (from, to) = w.trim_drag_points(ControlId::TrimStart, 137).unwrap();
    mouse(&w, WM_LBUTTONDOWN, from, true);
    let mid = Point {
        x: (from.x + to.x) / 2,
        y: from.y,
    };
    mouse(&w, WM_MOUSEMOVE, mid, true);
    mouse(&w, WM_MOUSEMOVE, to, true);
    mouse(&w, WM_LBUTTONUP, to, false);
    assert!(run_until(&w, Duration::from_secs(2), |w| {
        w.shown_counter() == Some(137)
    }));
    assert_eq!(w.position_frame(), 137);

    let trimmed = Clip(trimmed_path(&clip.0));
    key(&w, VK_RETURN.0);
    let title = clip_title(&trimmed.0);
    let done = run_until(&w, Duration::from_secs(20), |w| {
        title_of(w.hwnd()) == title && w.shown_counter().is_some() && !w.is_trimming()
    });
    assert!(done, "{} / {}", title_of(w.hwnd()), title);
    assert!(trimmed.0.exists());
    assert_eq!(w.path(), trimmed.0);
    assert_eq!(w.shown_counter(), Some(137));
    drop(w);
}

fn has_keyboard(hwnd: HWND) -> bool {
    // SAFETY: plain queries on our own thread and window.
    unsafe { GetForegroundWindow() == hwnd && GetFocus() == hwnd }
}

fn keyboard_state(w: &ClipWindow) -> String {
    // SAFETY: plain queries on our own thread.
    let (fg, focus) = unsafe { (GetForegroundWindow(), GetFocus()) };
    format!(
        "fg={} ({fg:?}), focus={focus:?}, ours={:#x}, shown={}",
        snip_win::front::describe_window(fg.0 as isize),
        w.hwnd(),
        w.shown(),
    )
}

/// Sends Ctrl + `letter` once the clip window holds the foreground and keyboard focus after
/// pumping any activation messages.
fn ctrl_key(w: &ClipWindow, letter: u8) {
    let hwnd = HWND(w.hwnd() as *mut _);
    let ready = run_until(w, Duration::from_secs(2), |_| {
        if has_keyboard(hwnd) {
            return true;
        }
        let _ = snip_win::take_foreground(w.hwnd());
        false
    });
    assert!(
        ready,
        "clip window never got keyboard focus ({})",
        keyboard_state(w)
    );
    let k = VIRTUAL_KEY(u16::from(letter));
    let keys = [
        press(VK_CONTROL, false),
        press(k, false),
        press(k, true),
        press(VK_CONTROL, true),
    ];
    // SAFETY: the inputs are live, complete keyboard inputs.
    let sent = unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };
    assert_eq!(sent, 4);
}

/// Ctrl+G opens the GIF panel; Export (its Save dialog answered with a scratch path)
/// writes a GIF there, the panel closes and the window's toast says "File saved".
#[test]
#[ignore = "desktop: shows a window over the test pattern and sends keys. When the user is away, run `cargo test -p snip-video --test all clip::ctrl_g_exports_a_gif_and_says_done -- --ignored --exact`"]
fn ctrl_g_exports_a_gif_and_says_done() {
    log_to_test();
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("gif-export", 3, &device);
    snip_media::remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    let out = Clip(clip.0.with_extension("gif"));
    let (w, _) = window_on(&clip);
    assert!(run_until(&w, Duration::from_secs(2), |w| w
        .shown_counter()
        .is_some()));
    let to = out.0.clone();
    w.set_gif_seams(GifSeams {
        save_dialog: Arc::new(move |_, name: &str, _: &Path| {
            assert!(name.ends_with(".gif"), "{name}");
            Some(to.clone())
        }),
        clipboard: Arc::new(|| panic!("Export asked for a clipboard ticket")),
        copy_folder: None,
    });
    ctrl_key(&w, b'G');
    assert!(
        run_until(&w, Duration::from_secs(2), ClipWindow::gif_panel_open),
        "GIF panel did not open ({})",
        keyboard_state(&w)
    );
    w.press_gif(ControlId::GifExport);
    let done = run_until(&w, Duration::from_secs(20), |w| {
        w.toast_text().as_deref() == Some(snip_video::clip_window::SAVED)
    });
    assert!(done, "{:?}", w.toast_text());
    assert!(run_until(&w, Duration::from_secs(1), |w| !w.gif_panel_open()));
    let bytes = std::fs::read(&out.0).unwrap();
    assert!(bytes.starts_with(b"GIF89a"), "not a GIF");
}

/// A scratch folder the test makes, deleted (with what is in it) when dropped.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Delete's removal for good (after the question) removes the file: one this test makes in
/// its own scratch folder, never another.
#[test]
fn delete_for_good_removes_the_file() {
    let folder = Folder(
        Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video"))
            .join(format!("delete-for-good-{}", std::process::id())),
    );
    std::fs::create_dir_all(&folder.0).unwrap();
    let clip = folder.0.join("Screen Recording 1.mp4");
    std::fs::write(&clip, b"clip").unwrap();
    let remove = |p: &Path| std::fs::remove_file(p);
    assert_eq!(delete_for_good(&clip, &remove), DeleteEnd::Gone);
    assert!(!clip.exists());
    // Gone already: a failure, as a file in use would be.
    assert_eq!(delete_for_good(&clip, &remove), DeleteEnd::Failed);
}

/// Copy writes "<clip>.gif" into Copy's folder and puts that one path on the clipboard.
#[test]
#[ignore = "desktop: sends Ctrl+G to the clip window and uses the clipboard. When the user is away, run `cargo test -p snip-video --test all clip::gif_copy_puts_one_gif_on_the_clipboard -- --ignored --exact`"]
fn gif_copy_puts_one_gif_on_the_clipboard() {
    log_to_test();
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("gif-copy", 2, &device);
    snip_media::remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    let folder = Folder(
        clip.0
            .with_file_name(format!("gif-copy-{}", std::process::id())),
    );
    let _ = std::fs::remove_dir_all(&folder.0);
    let (w, _) = window_on(&clip);
    assert!(run_until(&w, Duration::from_secs(2), |w| w
        .shown_counter()
        .is_some()));
    w.set_gif_seams(GifSeams {
        copy_folder: Some(folder.0.clone()),
        ..GifSeams::default()
    });
    ctrl_key(&w, b'G');
    assert!(
        run_until(&w, Duration::from_secs(2), ClipWindow::gif_panel_open),
        "GIF panel did not open ({})",
        keyboard_state(&w)
    );
    w.press_gif(ControlId::GifCopy);
    let expected = folder.0.join(snip_video::gif_panel::gif_name(&clip.0));
    let copied = run_until(&w, Duration::from_secs(20), |_| {
        snip_output::read_files().is_some_and(|(files, _)| files == [expected.clone()])
    });
    assert!(copied, "{:?}", snip_output::read_files());
    assert!(run_until(&w, Duration::from_secs(1), |w| {
        w.toast_text().as_deref() == Some(snip_video::clip_window::COPIED)
    }));
    assert!(std::fs::read(&expected).unwrap().starts_with(b"GIF89a"));
}
