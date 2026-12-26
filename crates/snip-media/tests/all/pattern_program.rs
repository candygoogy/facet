//! `pattern.exe` on the screen, for the desktop tests: they capture it, never the real desktop.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;

use snip_ipc::{PixelRect, Target};
use snip_media::test_programs::{VIDEO_PATTERN_TITLE, windows_of};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// A started `pattern.exe`, ended on drop.
pub struct Pattern(Child);

impl Drop for Pattern {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn pattern_exe() -> PathBuf {
    snip_media::test_programs::test_program("pattern.exe").unwrap_or_else(|e| panic!("{e}"))
}

fn start(args: &[&str]) -> Pattern {
    Pattern(Command::new(pattern_exe()).args(args).spawn().unwrap())
}

/// The full-screen pattern, then the video pattern window over it (its client area `size`,
/// started with `extra` arguments too), and that window.
pub fn patterns(size: &str, extra: &[&str]) -> (Pattern, Pattern, HWND) {
    snip_win::set_dpi_awareness().unwrap();
    let back = start(&[]);
    thread::sleep(Duration::from_millis(500));
    let front = start(&[&["--video", "--size", size], extra].concat());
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

pub fn window_target(hwnd: HWND) -> Target {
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
pub fn client_zone(hwnd: HWND) -> Target {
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
