//! Measuring runs for recording (ignored; numbers only, nothing asserted beyond sanity):
//! making the writer when the one made ahead is for another size, the cost of each recorded
//! frame and the memory while recording, Stop until the file is plain, opening the clip and
//! trimming it. Generated frames and sound, no capture. Each test uses the GPU.
//! Both recording_at_4k60 and what_a_closed_clip_leaves_on_the_media_device open
//! a player before muting it and can use the playback device.
//!
//! List the names with `cargo test --release -p snip-media --test all -- --ignored --list measure::`.
//! Run just one per process, since the writer made ahead belongs to the process.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_media::*;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, GetThreadTimes,
};

use crate::clips::{Clip, texture};

/// The zone of the user's recordings (from Facet's log, 2026-12-22): not the size kept.
const ZONE: Size = Size { w: 2564, h: 1556 };
/// The size kept from the recording before.
const KEPT: Size = Size { w: 2564, h: 1856 };
const FPS: u8 = 60;
const RATE: usize = 48_000;

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn filetime_100ns(f: FILETIME) -> u64 {
    (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime)
}

/// Kernel + user time of this thread, in ms.
fn thread_cpu_ms() -> f64 {
    let (mut c, mut e, mut k, mut u) = Default::default();
    // SAFETY: the pseudo handle is always valid; the out pointers are valid.
    unsafe { GetThreadTimes(GetCurrentThread(), &mut c, &mut e, &mut k, &mut u) }.unwrap();
    (filetime_100ns(k) + filetime_100ns(u)) as f64 / 10_000.0
}

/// Kernel + user time of the process, in ms.
fn process_cpu_ms() -> f64 {
    let (mut c, mut e, mut k, mut u) = Default::default();
    // SAFETY: as above.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }.unwrap();
    (filetime_100ns(k) + filetime_100ns(u)) as f64 / 10_000.0
}

/// (private MB, page faults so far).
fn memory() -> (f64, u32) {
    let mut m = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` is sized as `cb` says; the pseudo handle is valid.
    unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), std::ptr::from_mut(&mut m).cast(), m.cb)
    }
    .unwrap();
    (m.PrivateUsage as f64 / 1_048_576.0, m.PageFaultCount)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

/// A busy BGRA frame: panels, rows of "text" and a noisy photo area moved by `n`.
fn busy_texture(device: &GraphicsDevice, size: Size, n: u64) -> ID3D11Texture2D {
    let stride = size.w as usize * 4;
    let mut bgra = vec![0u8; stride * size.h as usize];
    let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ n;
    for y in 0..size.h as usize {
        for x in 0..size.w as usize {
            let i = y * stride + x * 4;
            let px: [u8; 3] = if x < size.w as usize / 4 {
                [40, 44, 52]
            } else if y % 22 < 14
                && !(x / 7 + y / 22 + n as usize).is_multiple_of(9)
                && x < size.w as usize * 3 / 4
            {
                [230, 230, 230]
            } else if x >= size.w as usize * 3 / 4 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let v = (seed & 0xFF) as u8;
                [v, v / 2 + (y % 128) as u8, 255 - v]
            } else {
                [250, 250, 250]
            };
            bgra[i..i + 4].copy_from_slice(&[px[0], px[1], px[2], 255]);
        }
    }
    texture(device, size, Some(&bgra))
}

/// Silence with a quiet tone, one frame's share.
fn sound(n: u64) -> Vec<f32> {
    let per = RATE / usize::from(FPS);
    (0..per)
        .flat_map(|i| {
            let t = (n as usize * per + i) as f32 / RATE as f32;
            let v = 0.1 * (t * 440.0 * std::f32::consts::TAU).sin();
            [v, v]
        })
        .collect()
}

fn measure_writer(case: &str, name: &str, first: Size, second: Option<Size>, reused: bool) {
    let pre = MediaDevice::new().unwrap();
    let warm = |size| {
        let t = Instant::now();
        assert!(warm_encoder_for(pre.device(), size, FPS).unwrap());
        t.elapsed()
    };
    let initial = warm(first);
    let again = second.map(warm);
    let clip = Clip::new(name);
    let t = Instant::now();
    let w = VideoWriter::create(&clip.0, ZONE, FPS, pre.device()).unwrap();
    let made = t.elapsed();
    assert_eq!(w.reused(), reused);
    let again = again
        .map(|d| format!(" again_ms={:.1}", ms(d)))
        .unwrap_or_default();
    println!(
        "MEASURE writer case={case} warm_ms={:.1}{again} create_ms={:.1} kind={:?}",
        ms(initial),
        ms(made),
        w.kind()
    );
}

/// A 4K60 clip with sound as Facet's recorder writes one, kept at `SNIP_MEASURE_CLIP` between
/// runs (made there when missing, `SNIP_MEASURE_SECONDS` long, 18 s): busy frames at
/// capture-like times (up to 6 ms off their slot), and none while the screen stands still,
/// about one frame in eight and a still second from 4 s.
fn kept_still_screen_4k60_clip() -> PathBuf {
    let path = PathBuf::from(std::env::var("SNIP_MEASURE_CLIP").expect("SNIP_MEASURE_CLIP"));
    if path.exists() {
        return path;
    }
    let seconds: u64 = std::env::var("SNIP_MEASURE_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(18);
    let size = Size { w: 3840, h: 2160 };
    let pre = MediaDevice::new().unwrap();
    let device = pre.device();
    let frames: Vec<ID3D11Texture2D> = (0..8).map(|n| busy_texture(device, size, n)).collect();
    let sounds: Vec<Vec<f32>> = (0..60).map(sound).collect();
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut w = VideoWriter::create(&path, size, FPS, device).unwrap();
    let start = Instant::now();
    let last = seconds * u64::from(FPS) - 1;
    for n in 0..=last {
        let tt = time_of(n, FPS);
        let due = start + Duration::from_nanos(tt as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let still = seed % 8 == 3 || (4 * u64::from(FPS)..5 * u64::from(FPS)).contains(&n);
        if n == 0 || n == last || !still {
            let at = if n == 0 {
                0
            } else {
                tt + (seed % 120_001) as i64 - 60_000
            };
            let frame = SourceFrame {
                texture: frames[(n % 8) as usize].clone(),
                capture_time: at,
                content_size: size,
            };
            w.write_frame(&frame, at).unwrap();
        }
        w.write_audio(&sounds[(n % 60) as usize], tt).unwrap();
    }
    assert_eq!(w.dropped_busy(), 0);
    w.finish().unwrap();
    remux_to_plain(&path, Duration::from_secs(60)).unwrap();
    path
}

/// Gives back what `device`'s driver keeps, as `how` says: `none`, `flush` (the immediate
/// context flushed), `trim` (flushed, then `IDXGIDevice3::Trim`) or `clear` (its state
/// cleared first, as the renderer's idle trim does).
fn give(device: &GraphicsDevice, how: &str) {
    use windows::Win32::Graphics::Dxgi::IDXGIDevice3;
    use windows::core::Interface as _;
    if how == "none" {
        return;
    }
    let d3d = device.device();
    // SAFETY: plain calls on the live, multithread-protected device.
    unsafe {
        if let Ok(context) = d3d.GetImmediateContext() {
            if how == "clear" {
                context.ClearState();
            }
            context.Flush();
        }
        if how != "flush" {
            d3d.cast::<IDXGIDevice3>().unwrap().Trim();
        }
    }
}
