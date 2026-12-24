//! Timing and page faults of reading a selection back, on the graphics card when there is
//! one (WARP otherwise), from synthetic frozen pictures: no screen, no window. Run by hand,
//! in release; the numbers are provisional on a shared PC:
//! `cargo test --release -p snip-capture --features test-support --test all measure -- --ignored --nocapture`

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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

/// Each case's median: `copy_from_ms`, the card's copy is in and the copy thread starts;
/// `block_ms`, the clipboard's block is written (what the clipboard waits for); `p50_ms`,
/// the picture is in. All from `start_read`.
#[test]
#[ignore = "measure: run by hand"]
fn measure_readback_and_its_page_faults() {
    let (device, kind) = device();
    let one = [rect(0, 0, 3840, 2160)];
    let two = [rect(0, 0, 3840, 2160), rect(3840, 0, 7680, 2160)];
    let cases: [(&str, &[Rect], Rect, bool); 5] = [
        ("4k_full_tap", &one, rect(0, 0, 3840, 2160), true),
        ("4k_full", &one, rect(0, 0, 3840, 2160), false),
        ("4k_half_tap", &one, rect(500, 300, 2420, 1380), true),
        ("small", &one, rect(100, 100, 600, 500), false),
        ("two_4k_tap", &two, rect(0, 0, 7680, 2160), true),
    ];
    for (name, monitors, selection, tap) in cases {
        let layout = layout(monitors);
        let pictures: Vec<Bitmap> = layout
            .monitors()
            .iter()
            .map(|m| busy(m.bounds.size()))
            .collect();
        let frozen = Frozen::from_pictures(&device, &layout, &pictures).unwrap();
        let region = Region::Rect(selection);
        let (mut times, mut faults) = (Vec::new(), Vec::new());
        let (mut copying, mut tapped) = (Vec::new(), Vec::new());
        for round in 0..16 {
            let f0 = page_faults();
            let t = Instant::now();
            let mut readback = start_read(&frozen, &region).unwrap();
            let stamps = Stamps::default();
            if tap {
                readback.tap(Box::new(Block(Vec::new(), Arc::clone(&stamps))));
            }
            let deadline = t + Duration::from_secs(5);
            let picture = loop {
                if let Some(p) = readback.poll().unwrap() {
                    break p;
                }
                assert!(Instant::now() < deadline);
                std::hint::spin_loop();
            };
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let f = page_faults() - f0;
            assert_eq!(picture.bitmap.size, selection.size());
            drop(picture);
            // The first round makes the staging textures and wakes the threads.
            if round > 0 {
                times.push(ms);
                faults.push(f64::from(f));
                let since =
                    |i: usize| stamps.lock().unwrap()[i].map(|at| (at - t).as_secs_f64() * 1000.0);
                copying.extend(since(0));
                tapped.extend(since(1));
            }
        }
        let n = times.len();
        let (p50, max) = (
            median(&mut times.clone()),
            times.iter().copied().fold(0.0, f64::max),
        );
        let stage = |v: &mut Vec<f64>| {
            if v.is_empty() {
                "-".to_owned()
            } else {
                format!("{:.3}", median(v))
            }
        };
        eprintln!(
            "MEASURE readback {name} device={kind} n={n} p50_ms={p50:.3} max_ms={max:.3} faults_p50={:.0} \
             copy_from_ms={} block_ms={}",
            median(&mut faults),
            stage(&mut copying),
            stage(&mut tapped)
        );
    }
}

/// What a fresh staging texture per read costs against one kept: the card's copy of a 4K
/// picture into it, mapped and every page touched by the CPU, as a read back does.
#[test]
#[ignore = "measure: run by hand"]
fn measure_staging_fresh_against_reused() {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    let (device, kind) = device();
    // SAFETY: a plain getter on a valid device.
    let context = unsafe { device.GetImmediateContext() }.unwrap();
    let (w, h) = (3840u32, 2160u32);
    let picture = busy(Size { w, h });
    let desc = |staging: bool| D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: if staging {
            D3D11_USAGE_STAGING
        } else {
            D3D11_USAGE_DEFAULT
        },
        BindFlags: if staging {
            0
        } else {
            D3D11_BIND_SHADER_RESOURCE.0 as u32
        },
        CPUAccessFlags: if staging {
            D3D11_CPU_ACCESS_READ.0 as u32
        } else {
            0
        },
        MiscFlags: 0,
    };
    let make = |staging: bool, data: Option<&[u8]>| -> ID3D11Texture2D {
        let init = data.map(|d| D3D11_SUBRESOURCE_DATA {
            pSysMem: d.as_ptr().cast(),
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        });
        let mut t = None;
        // SAFETY: a valid description; the initial data holds `h` rows of `4 * w` bytes.
        unsafe {
            device.CreateTexture2D(
                &desc(staging),
                init.as_ref().map(std::ptr::from_ref),
                Some(&mut t),
            )
        }
        .unwrap();
        t.unwrap()
    };
    let source = make(false, Some(&picture.bgra));
    let kept = make(true, None);
    let mut sink = 0u64;
    let mut read = |staging: &ID3D11Texture2D| {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: same device and format, same size; mapped for reading, unmapped below.
        unsafe {
            context.CopyResource(staging, &source);
            context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            let p = mapped.pData.cast::<u8>();
            for y in (0..h as usize).step_by(1) {
                for x in (0..(w as usize * 4)).step_by(4096) {
                    sink = sink.wrapping_add(u64::from(*p.add(y * mapped.RowPitch as usize + x)));
                }
            }
            context.Unmap(staging, 0);
        }
    };
    read(&kept);
    let (mut fresh_ms, mut kept_ms, mut make_ms) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..15 {
        let t = Instant::now();
        let fresh = make(true, None);
        make_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        read(&fresh);
        fresh_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        drop(fresh);
        let t = Instant::now();
        read(&kept);
        kept_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    eprintln!(
        "MEASURE staging device={kind} fresh_p50_ms={:.3} of_it_create_p50_ms={:.3} kept_p50_ms={:.3} sink={sink}",
        median(&mut fresh_ms),
        median(&mut make_ms),
        median(&mut kept_ms)
    );
}

/// What the kept staging textures hold after a capture of two 4K monitors, before and after
/// they are let go, and what the next read costs with them and without.
#[test]
#[ignore = "measure: run by hand"]
fn measure_what_the_kept_staging_textures_hold() {
    use windows::Win32::Graphics::Dxgi::{
        DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
        DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIDevice,
    };
    use windows::core::Interface;
    let (device, kind) = device();
    let adapter: IDXGIAdapter3 = {
        let dxgi: IDXGIDevice = device.cast().unwrap();
        // SAFETY: a plain getter on a valid device.
        unsafe { dxgi.GetAdapter() }.unwrap().cast().unwrap()
    };
    // Local (the card's own) and non-local (shared) memory of this process, in MB.
    let used = || {
        [
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
            DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
        ]
        .map(|group| {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: a valid adapter and a live struct to fill.
            unsafe { adapter.QueryVideoMemoryInfo(0, group, &mut info) }.unwrap();
            info.CurrentUsage as f64 / 1_048_576.0
        })
    };
    let layout = layout(&[rect(0, 0, 3840, 2160), rect(3840, 0, 7680, 2160)]);
    let pictures: Vec<Bitmap> = layout
        .monitors()
        .iter()
        .map(|m| busy(m.bounds.size()))
        .collect();
    let frozen = Frozen::from_pictures(&device, &layout, &pictures).unwrap();
    let read = || {
        let t = Instant::now();
        let mut readback = start_read(&frozen, &Region::Rect(rect(0, 0, 7680, 2160))).unwrap();
        while readback.poll().unwrap().is_none() {
            std::hint::spin_loop();
        }
        t.elapsed().as_secs_f64() * 1000.0
    };
    read();
    let (mut kept_ms, mut fresh_ms) = (Vec::new(), Vec::new());
    for _ in 0..15 {
        kept_ms.push(read());
        snip_capture::release_kept_staging();
        fresh_ms.push(read());
    }
    // The card's driver frees what was released a little later.
    let settle = || std::thread::sleep(Duration::from_millis(500));
    settle();
    let kept = used();
    let textures = snip_capture::kept_staging(&device);
    let t = Instant::now();
    snip_capture::release_kept_staging();
    let release_ms = t.elapsed().as_secs_f64() * 1000.0;
    settle();
    let gone = used();
    eprintln!(
        "MEASURE kept staging device={kind} textures={textures} local_mb={:.1}->{:.1} shared_mb={:.1}->{:.1} \
         release_ms={release_ms:.3} read_p50_ms kept={:.3} after_release={:.3}",
        kept[0],
        gone[0],
        kept[1],
        gone[1],
        median(&mut kept_ms),
        median(&mut fresh_ms)
    );
}
