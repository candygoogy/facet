//! Hundreds of actions in one process, without a screen: does memory, handles, GPU memory or
//! the time per action grow? Each round is a capture of a made-up 4K screen (frozen and read
//! back, with the clipboard's block filled as Core's tap fills it, never the clipboard), the
//! PNG a copy hands over, an auto-save to a scratch folder, an editor that is never shown
//! (a pen stroke, a rectangle, undo, redo, saved over its file, closed) and a pin that is
//! never shown (zoomed, faded, closed). Ignored; numbers only:
//!
//! Use a debug build. The other tests in this target need the debug-only test registry.
//! Compare growth across rounds within the same debug build.
//! `cargo test -p snip-core --test all -- --ignored --exact long_run::hundreds_of_actions_in_one_process --nocapture`
//!
//! `SNIP_LONG_ROUNDS` rounds (300), figures every 25; then what Core's idle trim gives back.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use snip_capture::{Frozen, Tap, start_read};
use snip_core::{Editor, EditorOptions, PinManager, PinOptions};
use snip_geometry::{Bitmap, Layout, Monitor, MonitorId, Point, PointF, Rect, Region, Size};
use snip_render::{Backend, ControlId, Renderer};
use snip_settings::ImageFormat;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIDevice,
};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources, GetProcessHandleCount,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SendMessageW, TranslateMessage,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
};
use windows::core::Interface as _;

const SCREEN: Size = Size { w: 3840, h: 2160 };

fn layout() -> Layout {
    Layout::new(vec![Monitor {
        id: MonitorId(1),
        bounds: Rect {
            left: 0,
            top: 0,
            right: SCREEN.w as i32,
            bottom: SCREEN.h as i32,
        },
        scale_percent: 150,
        hdr: false,
    }])
    .unwrap()
}

/// A desktop-like picture: panels and rows of glyph strokes.
fn screen() -> Bitmap {
    let mut b = Bitmap::new(SCREEN);
    for y in 0..SCREEN.h {
        for x in 0..SCREEN.w {
            let panel = ((x / 640) * 37 + (y / 360) * 91) as u8;
            let px = if (y % 24) < 14 && (x % 9) < 2 && ((x / 9 + y / 24) % 7) != 0 {
                [20, 20, 24, 255]
            } else {
                [panel, panel.wrapping_add(40), panel.wrapping_add(80), 255]
            };
            let at = ((y * SCREEN.w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&px);
        }
    }
    b
}

/// The clipboard's block as Core's tap has it: fresh memory each capture.
struct Block(Vec<u8>);

impl Tap for Block {
    fn rows(&mut self, size: Size) -> Option<&mut [u8]> {
        self.0 = vec![0; size.w as usize * size.h as usize * 4];
        Some(&mut self.0)
    }

    fn done(self: Box<Self>, written: bool) {
        assert!(written);
    }
}

#[derive(Debug, Clone, Copy)]
struct Figures {
    private_mb: f64,
    handles: u32,
    gdi: u32,
    user: u32,
    gpu_mb: f64,
}

fn figures(renderer: &Renderer) -> Figures {
    let mut m = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let mut handles = 0u32;
    // SAFETY: plain queries on this process with live out pointers of the sizes given.
    unsafe {
        let me = GetCurrentProcess();
        K32GetProcessMemoryInfo(me, std::ptr::from_mut(&mut m).cast(), m.cb)
            .ok()
            .unwrap();
        GetProcessHandleCount(me, &mut handles).unwrap();
        let gdi = GetGuiResources(me, GR_GDIOBJECTS);
        let user = GetGuiResources(me, GR_USEROBJECTS);
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let gpu = renderer
            .device()
            .cast::<IDXGIDevice>()
            .and_then(|d| d.GetAdapter())
            .and_then(|a| a.cast::<IDXGIAdapter3>())
            .and_then(|a| a.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info))
            .map_or(f64::NAN, |()| info.CurrentUsage as f64 / 1_048_576.0);
        Figures {
            private_mb: m.PrivateUsage as f64 / 1_048_576.0,
            handles,
            gdi,
            user,
            gpu_mb: gpu,
        }
    }
}

impl std::fmt::Display for Figures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "private_mb={:.1} handles={} gdi={} user={} gpu_mb={:.1}",
            self.private_mb, self.handles, self.gdi, self.user, self.gpu_mb
        )
    }
}

fn lparam(p: Point) -> LPARAM {
    LPARAM((((p.y as u16 as u32) << 16) | (p.x as u16 as u32)) as isize)
}

fn send(hwnd: isize, msg: u32, wp: usize, p: Point) {
    // SAFETY: a message to our own window, on its thread.
    unsafe {
        SendMessageW(
            HWND(hwnd as *mut core::ffi::c_void),
            msg,
            Some(WPARAM(wp)),
            Some(lparam(p)),
        )
    };
}

fn click(e: &Editor, id: ControlId) {
    let r = e.control_rect(id).unwrap();
    let p = Point {
        x: (r.left + r.right) / 2,
        y: (r.top + r.bottom) / 2,
    };
    send(e.hwnd(), WM_LBUTTONDOWN, 1, p);
    send(e.hwnd(), WM_LBUTTONUP, 0, p);
}

fn drag(e: &Editor, points: &[(f32, f32)]) {
    let at: Vec<Point> = points
        .iter()
        .map(|&(x, y)| e.window_point(PointF { x, y }).unwrap())
        .collect();
    send(e.hwnd(), WM_LBUTTONDOWN, 1, at[0]);
    for p in &at {
        send(e.hwnd(), WM_MOUSEMOVE, 1, *p);
    }
    send(e.hwnd(), WM_LBUTTONUP, 0, *at.last().unwrap());
}

fn pump_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: `msg` came from PeekMessageW.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    done()
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

#[test]
#[ignore = "measure: hundreds of actions, numbers only"]
fn hundreds_of_actions_in_one_process() {
    let rounds: usize = std::env::var("SNIP_LONG_ROUNDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    snip_win::set_dpi_awareness().unwrap();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("snip-long-run-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let renderer = Renderer::new(Backend::Hardware).unwrap();
    let device = renderer.device();
    let layout = layout();
    let pictures = vec![screen()];
    let mut pins = PinManager::new(PinOptions {
        show: false,
        animate: Some(false),
    });
    let mut times: [Vec<f64>; 5] = Default::default();
    let names = ["capture", "copy_png", "save", "editor", "pin"];
    println!("LONG start {}", figures(&renderer));
    for round in 0..rounds {
        // The selection moves and changes size a little each round.
        let k = (round % 7) as i32;
        let selection = Rect {
            left: 200 + k * 13,
            top: 150 + k * 7,
            right: 200 + k * 13 + 1600 + k * 40,
            bottom: 150 + k * 7 + 900 + k * 20,
        };

        let t = Instant::now();
        let frozen = Frozen::from_pictures(&device, &layout, &pictures).unwrap();
        let mut readback = start_read(&frozen, &Region::Rect(selection)).unwrap();
        readback.tap(Box::new(Block(Vec::new())));
        let deadline = Instant::now() + Duration::from_secs(5);
        let picture = loop {
            if let Some(p) = readback.poll().unwrap() {
                break p;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        };
        drop(readback);
        drop(frozen);
        let bitmap = Arc::new(picture.bitmap);
        times[0].push(t.elapsed().as_secs_f64() * 1000.0);

        let t = Instant::now();
        let png = snip_output::encode_png(&bitmap);
        assert!(!png.is_empty());
        drop(png);
        times[1].push(t.elapsed().as_secs_f64() * 1000.0);

        let t = Instant::now();
        match snip_output::auto_save(
            &bitmap,
            &dir,
            &format!("shot-{round}.png"),
            ImageFormat::Png,
        ) {
            snip_output::SaveOutcome::Saved(path) => std::fs::remove_file(path).unwrap(),
            _ => panic!("the save failed"),
        }
        times[2].push(t.elapsed().as_secs_f64() * 1000.0);

        let t = Instant::now();
        let file = dir.join(format!("edited-{round}.png"));
        {
            let e = Editor::open_with(
                Arc::clone(&bitmap),
                None,
                EditorOptions {
                    show: false,
                    auto_copy: false,
                    ..EditorOptions::default()
                },
            )
            .unwrap();
            e.file_saved(file.clone());
            click(&e, ControlId::Pen);
            drag(
                &e,
                &[(50.0, 50.0), (120.0, 80.0), (200.0, 90.0), (260.0, 140.0)],
            );
            click(&e, ControlId::Shapes);
            drag(&e, &[(300.0, 200.0), (500.0, 320.0)]);
            click(&e, ControlId::Undo);
            click(&e, ControlId::Redo);
            assert_eq!(e.drawing().0, 2);
            click(&e, ControlId::More);
            click(&e, ControlId::MoreSave);
            assert!(pump_until(Duration::from_secs(10), || e.toast().is_some()));
            assert!(!e.is_modified());
        }
        std::fs::remove_file(&file).unwrap();
        times[3].push(t.elapsed().as_secs_f64() * 1000.0);

        let t = Instant::now();
        let small = {
            let mut b = Bitmap::new(Size { w: 400, h: 300 });
            for (row, out) in b
                .bgra
                .as_chunks_mut::<{ 400 * 4 }>()
                .0
                .iter_mut()
                .enumerate()
            {
                let from = row * bitmap.size.w as usize * 4;
                out.copy_from_slice(&bitmap.bgra[from..from + 400 * 4]);
            }
            b
        };
        let at = Point { x: 100, y: 120 };
        let id = pins.pin_bitmap(&renderer, &small, at).unwrap();
        let hwnd = pins.hwnd(id).unwrap();
        // Ctrl+wheel in twice, Shift+wheel fades, then a double click closes it.
        for keys in [0x0008usize, 0x0008, 0x0004] {
            let delta = if keys == 0x0004 { -120i16 } else { 120 } as u16 as usize;
            send(hwnd, WM_MOUSEWHEEL, (delta << 16) | keys, at);
        }
        send(hwnd, WM_LBUTTONDBLCLK, 1, Point { x: 5, y: 5 });
        let _ = pins.take_events();
        assert_eq!(pins.count(), 0);
        pump_until(Duration::ZERO, || true);
        times[4].push(t.elapsed().as_secs_f64() * 1000.0);

        if (round + 1).is_multiple_of(25) {
            let f = figures(&renderer);
            let per: Vec<String> = names
                .iter()
                .zip(times.iter_mut())
                .map(|(n, v)| format!("{n}_ms={:.2}", median(&mut v[round + 1 - 25..])))
                .collect();
            println!("LONG round={} {f} {}", round + 1, per.join(" "));
        }
    }
    // What Core's idle trim gives back (as `on_idle_trim_timer`, the parts this test has).
    snip_capture::trim_idle();
    renderer.trim_idle(0, true);
    std::thread::sleep(Duration::from_millis(300));
    println!("LONG after_idle_trim {}", figures(&renderer));
    let _ = std::fs::remove_dir_all(&dir);
}
