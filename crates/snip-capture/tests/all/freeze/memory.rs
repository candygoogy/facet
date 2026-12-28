//! Isolate capture from the overlay, renderer and clipboard. No synthetic full
//! frame uploads and no graphics memory queries in the middle of a burst.

use super::{DESKTOP, Pattern, device, setup};
use snip_capture::{
    CaptureError, Method, WarmDuplication, freeze_quick_with_defer, kept_staging, ms,
    start_luma_read, start_read, trim_idle,
};
use snip_geometry::{Bitmap, Rect, Region};
use std::sync::PoisonError;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::ID3D11Multithread;
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIDevice3,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::core::Interface;

fn private_mib() -> f64 {
    let mut m = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: this process and a live, full-size extended counter buffer.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut m).cast::<PROCESS_MEMORY_COUNTERS>(),
            m.cb,
        )
    }
    .unwrap();
    m.PrivateUsage as f64 / 1_048_576.0
}

/// As in Core, a large copy goes to the copy thread on poll.
fn ready<T>(mut poll: impl FnMut() -> Result<Option<T>, CaptureError>) -> T {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = poll().unwrap() {
            return value;
        }
        assert!(Instant::now() < until, "capture readback timed out");
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "desktop: captures the screen; run with --ignored when the user is away"]
fn fifty_captures_on_the_card() {
    let _one = DESKTOP.lock().unwrap_or_else(PoisonError::into_inner);
    let layout = setup();
    let _pattern = Pattern::show(&layout);
    let device = device();
    let mt: ID3D11Multithread = device.cast().unwrap();
    let dxgi: IDXGIDevice3 = device.cast().unwrap();
    // SAFETY: live hardware device. Enable sharing before using the clean worker.
    let (context, adapter) = unsafe {
        let _ = mt.SetMultithreadProtected(true);
        (
            device.GetImmediateContext().unwrap(),
            dxgi.GetAdapter().unwrap(),
        )
    };
    let adapter: IDXGIAdapter3 = adapter.cast().unwrap();
    let sample = |n: usize, stage: &str| {
        let private = private_mib();
        let [local, shared] = [
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL,
            DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
        ]
        .map(|group| {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: a live adapter and space for the result.
            unsafe { adapter.QueryVideoMemoryInfo(0, group, &mut info) }.unwrap();
            info.CurrentUsage as f64 / 1_048_576.0
        });
        eprintln!(
            "CARD n={n} {stage} private={private:.1} local={local:.1} shared={shared:.1} MiB staging={}",
            kept_staging(&device)
        );
        private
    };

    let monitor = layout.monitors()[0].bounds;
    let crop = Rect {
        right: monitor.right.min(monitor.left.saturating_add(1600)),
        bottom: monitor.bottom.min(monitor.top.saturating_add(900)),
        ..monitor
    };
    let capture = || {
        let started = Instant::now();
        let mut warm = WarmDuplication::make(&device, &layout);
        warm.make_pictures(&layout);
        let key = Instant::now();
        let mut frozen = freeze_quick_with_defer(&device, &layout, Some(warm), true).unwrap();
        let freeze = key.elapsed();
        frozen.settle();
        // Exercise the full read used for panels and the selection read used for copy.
        let mut grid = start_luma_read(&frozen, layout.virtual_bounds(), Vec::new()).unwrap();
        let luma = ready(|| grid.poll());
        let copy = Instant::now();
        let mut read = start_read(&frozen, &Region::Rect(crop)).unwrap();
        let picture = ready(|| read.poll());
        let times = [ms(freeze), ms(copy.elapsed()), ms(started.elapsed())];
        assert!(!picture.all_black, "the test pattern should be visible");
        assert_eq!(picture.bitmap.size, crop.size());
        assert_eq!(luma.size, layout.virtual_bounds().size());
        (picture.bitmap, frozen.method(), times)
    };

    sample(0, "before");
    let mut single = 0.0;
    for n in [1, 50] {
        let mut last: Option<Bitmap> = None;
        let mut methods = [0; 3];
        let mut times = Vec::with_capacity(n);
        for i in 1..=n {
            let (bitmap, method, elapsed) = capture();
            last = Some(bitmap);
            methods[match method {
                Method::Duplication => 0,
                Method::GraphicsCapture => 1,
                Method::ScreenCopy => 2,
            }] += 1;
            times.push(elapsed);
            if matches!(i, 1 | 5 | 10 | 25) && i < n {
                eprintln!("CARD n={n} at={i} private={:.1} MiB", private_mib());
            }
        }
        sample(n, "last-picture");
        drop(last);
        sample(n, "dropped");
        trim_idle();
        // SAFETY: match the driver's part of Renderer::trim_idle on this thread
        // after releasing every frozen picture, readback and staging texture.
        unsafe {
            context.ClearState();
            context.Flush();
            dxgi.Trim();
        }
        sample(n, "trim");
        assert_eq!(kept_staging(&device), 0);
        // The hardware driver may return memory asynchronously after Trim.
        std::thread::sleep(Duration::from_millis(500));
        let idle = sample(n, "settled");
        let p50 = [0, 1, 2].map(|i| {
            times.sort_unstable_by(|a, b| a[i].total_cmp(&b[i]));
            times[n / 2][i]
        });
        eprintln!(
            "CARD n={n} duplication/graphics/screen={methods:?} p50_ms freeze/copy/total={p50:.3?}"
        );
        if n == 1 {
            single = idle;
        } else {
            let (_, _, next) = capture();
            eprintln!(
                "CARD idle_delta={:.1} MiB next_ms freeze/copy/total={next:.3?}",
                idle - single
            );
        }
    }
}
