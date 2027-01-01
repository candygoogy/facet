//! Timing and page faults of reading a selection back, on the graphics card when there is
//! one (WARP otherwise), from synthetic frozen pictures: no screen, no window. Numbers are
//! provisional on a shared PC.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use snip_capture::{Frozen, Tap, start_read};
use snip_geometry::{Bitmap, Layout, Monitor, MonitorId, Rect, Region, Size};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;

#[expect(
    clippy::panic,
    reason = "the measurement needs either a hardware or a WARP device"
)]
fn device() -> (ID3D11Device, &'static str) {
    for (kind, name) in [
        (D3D_DRIVER_TYPE_HARDWARE, "hardware"),
        (D3D_DRIVER_TYPE_WARP, "warp"),
    ] {
        let mut device = None;
        // SAFETY: the out pointer is valid; no adapter means the default one of `kind`.
        let made = unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        };
        if made.is_ok()
            && let Some(device) = device
        {
            return (device, name);
        }
    }
    panic!("no Direct3D device");
}

fn page_faults() -> u32 {
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: the pseudo handle of this process and a counters struct of the size given.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) }
        .ok()
        .unwrap();
    counters.PageFaultCount
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

fn layout(monitors: &[Rect]) -> Layout {
    Layout::new(
        monitors
            .iter()
            .enumerate()
            .map(|(i, &bounds)| Monitor {
                id: MonitorId(i as u32 + 1),
                bounds,
                scale_percent: 150,
                hdr: false,
            })
            .collect(),
    )
    .unwrap()
}

/// A desktop-like picture: panels, rows of glyph strokes and a noisy photo.
fn busy(size: Size) -> Bitmap {
    let mut b = Bitmap::new(size);
    let (w, h) = (size.w, size.h);
    let mut seed = 0x2545_f491_u32;
    for y in 0..h {
        for x in 0..w {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let panel = ((x / 640) * 37 + (y / 360) * 91) as u8;
            let px = if (x % 1280) > 900 && (y % 1080) > 700 {
                let n = (seed & 31) as u8;
                [
                    (x as u8).wrapping_add(n),
                    (y as u8).wrapping_add(n),
                    n.wrapping_mul(3),
                    0,
                ]
            } else if (y % 24) < 14 && (x % 9) < 2 && ((x / 9 + y / 24) % 7) != 0 {
                [20, 20, 24, 0]
            } else {
                [panel, panel.wrapping_add(40), panel.wrapping_add(80), 0]
            };
            let at = ((y * w + x) * 4) as usize;
            b.bgra[at..at + 4].copy_from_slice(&px);
        }
    }
    b
}

/// When the copy thread asked for the rows (the card's copy is in and mapped) and when it
/// had written them all.
type Stamps = Arc<Mutex<[Option<Instant>; 2]>>;

/// The clipboard's block as Core's tap has it: fresh memory each capture.
struct Block(Vec<u8>, Stamps);

impl Tap for Block {
    fn rows(&mut self, size: Size) -> Option<&mut [u8]> {
        self.1.lock().unwrap()[0] = Some(Instant::now());
        let len = size.w as usize * size.h as usize * 4;
        // Zeroed by Windows as each page is first written, as the clipboard's fresh block is.
        self.0 = vec![0; len];
        Some(&mut self.0)
    }

    fn done(self: Box<Self>, written: bool) {
        assert!(written);
        self.1.lock().unwrap()[1] = Some(Instant::now());
    }
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}
