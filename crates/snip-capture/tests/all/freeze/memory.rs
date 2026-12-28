//! Isolate capture from the overlay, renderer and clipboard. No synthetic full
//! frame uploads and no graphics memory queries in the middle of a burst.

use super::{DESKTOP, Pattern, device, setup};
use snip_capture::{
    CaptureError, Method, SparePictures, WarmDuplication, freeze_quick_with_defer, kept_staging,
    ms, start_luma_read, start_read, trim_idle,
};
use snip_geometry::{Bitmap, Layout, Rect, Region};
use std::sync::PoisonError;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Multithread};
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
#[ignore = "desktop-measure: captures the screen; run with --ignored when the user is away"]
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
    let capture = |case: Burst, spare: &mut Option<SparePictures>| {
        let started = Instant::now();
        let mut warm = (!matches!(case, Burst::Cold | Burst::ColdReuse))
            .then(|| WarmDuplication::make(&device, &layout));
        if let Some(old) = spare.take() {
            warm = Some(old.attach(warm));
        }
        if !matches!(
            case,
            Burst::NoPreparedPicture | Burst::Cold | Burst::ColdReuse
        ) && let Some(warm) = &mut warm
        {
            warm.make_pictures(&layout);
        }
        let key = Instant::now();
        let mut frozen = freeze_quick_with_defer(&device, &layout, warm, true).unwrap();
        let freeze = key.elapsed();
        frozen.settle();
        // Exercise the full read used for panels and the selection read used for copy.
        let luma = (case != Burst::NoLuma).then(|| {
            let mut grid = start_luma_read(&frozen, layout.virtual_bounds(), Vec::new()).unwrap();
            ready(|| grid.poll())
        });
        let copy = Instant::now();
        let mut read = start_read(&frozen, &Region::Rect(crop)).unwrap();
        let picture = ready(|| read.poll());
        let times = [ms(freeze), ms(copy.elapsed()), ms(started.elapsed())];
        assert!(!picture.all_black, "the test pattern should be visible");
        assert_eq!(picture.bitmap.size, crop.size());
        if let Some(luma) = luma {
            assert_eq!(luma.size, layout.virtual_bounds().size());
        }
        let method = frozen.method();
        if matches!(case, Burst::Reuse | Burst::ColdReuse) {
            *spare = frozen.into_pictures();
        }
        (picture.bitmap, method, times)
    };

    sample(0, "before");
    let mut single = 0.0;
    for (n, case) in [(1, Burst::Normal), (50, Burst::Normal), (50, Burst::Reuse)] {
        eprintln!("CARD n={n} case={case:?}");
        let mut spare = None;
        let mut last: Option<Bitmap> = None;
        let mut methods = [0; 3];
        let mut times = Vec::with_capacity(n);
        for i in 1..=n {
            let (bitmap, method, elapsed) = capture(case, &mut spare);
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
        drop(spare);
        sample(n, "dropped");
        idle(&context, &dxgi);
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
            let (_, _, next) = capture(Burst::Normal, &mut None);
            eprintln!(
                "CARD idle_delta={:.1} MiB next_ms freeze/copy/total={next:.3?}",
                idle - single
            );
        }
    }
    isolate_bursts(&device, &context, &dxgi, &layout, capture);
}

fn idle(context: &ID3D11DeviceContext, dxgi: &IDXGIDevice3) {
    trim_idle();
    // SAFETY: match the driver's part of Renderer::trim_idle on this thread
    // after releasing every frozen picture, readback and staging texture.
    unsafe {
        context.ClearState();
        context.Flush();
        dxgi.Trim();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Burst {
    Normal,
    NoPreparedPicture,
    NoLuma,
    TrimDriver,
    Reuse,
    Cold,
    ColdReuse,
}

/// Separate the sessions, picture warm-up, full staging read and driver caches.
/// A successful map has waited for this frame's graphics work already. No new
/// completion query, sleep or driver memory query between captures.
fn isolate_bursts(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    dxgi: &IDXGIDevice3,
    layout: &Layout,
    capture: impl Fn(Burst, &mut Option<SparePictures>) -> (Bitmap, Method, [f64; 3]),
) {
    for (pictures, reuse) in [(false, false), (true, false), (true, true)] {
        idle(context, dxgi);
        let before = private_mib();
        let mut spare: Option<SparePictures> = None;
        let (mut made, mut touched) = (0, 0);
        let mut first = 0.0;
        for i in 0..12 {
            let mut warm = WarmDuplication::make(device, layout);
            if let Some(old) = spare.take() {
                warm = old.attach(Some(warm));
            }
            made += warm.len();
            if pictures {
                touched += warm.make_pictures(layout);
            }
            if reuse {
                spare = warm.into_pictures();
            } else {
                drop(warm);
            }
            if i == 0 {
                first = private_mib();
            }
        }
        let last = private_mib();
        drop(spare);
        idle(context, dxgi);
        eprintln!(
            "PREFIX n=12 sessions={made} pictures={touched} reuse={reuse} MiB before={before:.1} \
             first={first:.1} last={last:.1} idle={:.1}",
            private_mib()
        );
    }

    let mut cases = [
        Burst::Normal,
        Burst::NoPreparedPicture,
        Burst::NoLuma,
        Burst::TrimDriver,
        Burst::Reuse,
        Burst::Cold,
        Burst::ColdReuse,
    ];
    for round in 1..=4 {
        for case in cases {
            idle(context, dxgi);
            let before = private_mib();
            let mut usage = [0.0; 21];
            let mut times = [[0.0; 3]; 21];
            let mut next = Vec::new();
            let mut trims = Vec::new();
            let mut duplication = 0;
            let mut spare = None;
            for (i, time) in times.iter_mut().enumerate() {
                let (bitmap, method, elapsed) = capture(case, &mut spare);
                drop(bitmap);
                duplication += usize::from(method == Method::Duplication);
                *time = elapsed;
                usage[i] = private_mib();
                if i > 0 && i % 4 == 0 {
                    next.push(elapsed);
                }
                if case == Burst::TrimDriver && (i + 1) % 4 == 0 {
                    let at = Instant::now();
                    // SAFETY: between captures, with no pending read or drawing.
                    // Keep the staging texture in the same cache as the control.
                    unsafe { dxgi.Trim() };
                    trims.push(ms(at.elapsed()));
                }
            }
            drop(spare);
            let peak = usage.into_iter().fold(0.0, f64::max);
            // SAFETY: the same live immediate context and device on this thread.
            unsafe { context.Flush() };
            let flushed = private_mib();
            // SAFETY: the last frame and readbacks have been dropped.
            unsafe { dxgi.Trim() };
            let driver = private_mib();
            eprintln!(
                "BURST {round} {case:?} dda={duplication} MiB before={before:.1} \
                 at1_5_10_21={:.1?} peak={peak:.1} flush={flushed:.1} driver={driver:.1} \
                 staging={} ms_freeze_copy_total p50={:.3?} p95={:.3?} after_four={:.3?} trim_ms={trims:.3?}",
                [usage[0], usage[4], usage[9], usage[20]],
                kept_staging(device),
                percentile(&mut times[1..], 50),
                percentile(&mut times[1..], 95),
                percentile(&mut next, 50)
            );
        }
        cases.reverse();
    }
    idle(context, dxgi);
}

fn percentile(times: &mut [[f64; 3]], p: usize) -> [f64; 3] {
    let index = (times.len() * p).div_ceil(100) - 1;
    [0, 1, 2].map(|i| {
        times.sort_unstable_by(|a, b| a[i].total_cmp(&b[i]));
        times[index][i]
    })
}
