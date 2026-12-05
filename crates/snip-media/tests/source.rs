//! The frame source against the test pattern. Every test here captures the screen, so all are
//! ignored by default; run them with `--ignored` when nobody is using the screen. Each shows the
//! full-screen pattern on every monitor first and `pattern.exe --video --size 800x600` over it,
//! so no capture ever holds the real desktop.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_geometry::video::even_size;
use snip_ipc::{PixelRect, Target};
use snip_media::marks::read_counter;
use snip_media::test_programs::{VIDEO_PATTERN_TITLE, windows_of};
use snip_media::{GraphicsDevice, Source, SourceEvent, SourceFrame};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, PostMessageW, SW_MINIMIZE, SW_RESTORE, SWP_NOMOVE, SWP_NOZORDER, SetWindowPos,
    ShowWindow, WM_CLOSE,
};

/// One desktop test at a time.
static DESKTOP: Mutex<()> = Mutex::new(());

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

/// The full-screen pattern, then the video pattern window over it, and that window.
fn patterns() -> (Pattern, Pattern, HWND) {
    snip_win::set_dpi_awareness().unwrap();
    let back = start(&[]);
    thread::sleep(Duration::from_millis(500));
    let front = start(&["--video", "--size", "800x600"]);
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

/// The window's outer size (DWM's frame bounds, without the invisible resize borders).
fn window_outer_size(hwnd: HWND) -> Size {
    snip_capture::window_snapshot()
        .into_iter()
        .find(|w| w.id == hwnd.0 as u64)
        .unwrap()
        .bounds
        .size()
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

/// The window's client area on its monitor.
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

/// The frame's pixels, top-down BGRA, and the row stride.
fn pixels(g: &GraphicsDevice, f: &SourceFrame) -> (Vec<u8>, usize) {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: a plain getter on a live texture.
    unsafe { f.texture.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;
    let mut staging = None;
    // SAFETY: the description is valid; the map is undone below.
    unsafe {
        g.device()
            .CreateTexture2D(&desc, None, Some(&mut staging))
            .unwrap();
        let staging = staging.unwrap();
        let ctx = g.device().GetImmediateContext().unwrap();
        ctx.CopyResource(&staging, &f.texture);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
            .unwrap();
        let len = m.RowPitch as usize * desc.Height as usize;
        let out = std::slice::from_raw_parts(m.pData.cast::<u8>(), len).to_vec();
        ctx.Unmap(&staging, 0);
        (out, m.RowPitch as usize)
    }
}

/// The next event other than a frame, waiting up to `limit`.
fn next_notice(source: &mut Source, limit: Duration) -> Option<SourceEvent> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        match source.next(50) {
            Some(SourceEvent::Frame(_)) | None => {}
            other => return other,
        }
    }
    None
}

#[test]
#[ignore = "desktop: captures the test pattern; run with --ignored when the user is away"]
fn zone_frames_arrive_and_count_up() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let g = GraphicsDevice::new().unwrap();
    let mut source = Source::open(&client_zone(hwnd), false, &g).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut counters = Vec::new();
    while counters.len() < 120 && Instant::now() < deadline {
        if let Some(SourceEvent::Frame(f)) = source.next(100) {
            let (px, stride) = pixels(&g, &f);
            if let Some(n) = read_counter(&px, stride) {
                counters.push(n);
            }
        }
    }
    source.close();
    assert!(counters.len() >= 120, "{} frames in 3 s", counters.len());
    assert!(
        counters.windows(2).all(|w| w[1] > w[0]),
        "the counter does not increase: {counters:?}"
    );
}

#[test]
#[ignore = "desktop: captures the test pattern; run with --ignored when the user is away"]
fn window_keeps_its_size_after_a_resize() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let g = GraphicsDevice::new().unwrap();
    // A window recording holds the whole window as Graphics Capture gives it, title bar and
    // frame too (spec 8.1 records "Window", as Window mode's screenshots do): the 800x600
    // client area plus the frame, made even. The window says its outer size itself.
    let outer = window_outer_size(hwnd);
    let mut source = Source::open(&window_target(hwnd), false, &g).unwrap();
    let start = even_size(outer);
    assert_eq!(
        source.video_size(),
        start,
        "video size against the window's frame bounds {}x{} (client 800x600)",
        outer.w,
        outer.h
    );
    // SAFETY: the pattern window is ours to resize.
    unsafe { SetWindowPos(hwnd, None, 0, 0, 400, 300, SWP_NOMOVE | SWP_NOZORDER) }.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut seen = 0;
    while Instant::now() < deadline {
        if let Some(SourceEvent::Frame(f)) = source.next(100) {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: a plain getter on a live texture.
            unsafe { f.texture.GetDesc(&mut desc) };
            assert_eq!((desc.Width, desc.Height), (start.w, start.h));
            assert!(f.content_size.w <= start.w && f.content_size.h <= start.h);
            seen += 1;
        }
    }
    source.close();
    assert!(seen > 0, "no frame after the resize");
}

#[test]
#[ignore = "desktop: captures the test pattern; run with --ignored when the user is away"]
fn closing_the_window_reports_target_closed() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let g = GraphicsDevice::new().unwrap();
    let mut source = Source::open(&window_target(hwnd), false, &g).unwrap();
    // SAFETY: asks the pattern window, which is ours, to close.
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
    let got = next_notice(&mut source, Duration::from_secs(1));
    assert!(matches!(got, Some(SourceEvent::TargetClosed)), "{got:?}");
    source.close();
}

#[test]
#[ignore = "desktop: captures the test pattern; run with --ignored when the user is away"]
fn minimising_and_restoring_are_reported() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let (_back, _front, hwnd) = patterns();
    let g = GraphicsDevice::new().unwrap();
    let mut source = Source::open(&window_target(hwnd), false, &g).unwrap();
    // SAFETY: the pattern window is ours.
    let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
    let got = next_notice(&mut source, Duration::from_secs(1));
    assert!(matches!(got, Some(SourceEvent::TargetMinimised)), "{got:?}");
    // SAFETY: as above.
    let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
    let got = next_notice(&mut source, Duration::from_secs(1));
    assert!(matches!(got, Some(SourceEvent::TargetRestored)), "{got:?}");
    source.close();
}
