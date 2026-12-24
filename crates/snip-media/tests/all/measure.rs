//! Measuring runs for recording (ignored; numbers only, nothing asserted beyond sanity):
//! making the writer when the one made ahead is for another size, the cost of each recorded
//! frame and the memory while recording, Stop until the file is plain, opening the clip and
//! trimming it. Generated frames, no screen and no sound device. Each test once per process:
//! the writer made ahead is the process's.
//!
//! `cargo test --release -p snip-media --test all measure:: -- --ignored --nocapture --exact <name>`

#![allow(unsafe_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_media::*;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, GetThreadTimes,
};

/// The zone of the user's recordings (from Facet's log, 2026-12-22): not the size kept.
const ZONE: Size = Size { w: 2564, h: 1556 };
/// The size kept from the recording before.
const KEPT: Size = Size { w: 2564, h: 1856 };
const FPS: u8 = 60;
const RATE: usize = 48_000;

struct Clip(PathBuf);

impl Clip {
    fn new(name: &str) -> Clip {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-measure"));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Clip(path)
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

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
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.w,
        Height: size.h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: bgra.as_ptr().cast(),
        SysMemPitch: stride as u32,
        SysMemSlicePitch: 0,
    };
    let mut texture = None;
    // SAFETY: `desc` and `data` describe `bgra`, which outlives the call.
    unsafe {
        device
            .device()
            .CreateTexture2D(&desc, Some(&data), Some(&mut texture))
    }
    .unwrap();
    texture.unwrap()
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

/// Writer creation for the user's zone when the writer made ahead is for the recording
/// before's size (as in all five of the user's recordings of 2026-12-22).
#[test]
#[ignore = "measure: needs the GPU encoder"]
fn writer_when_the_one_kept_is_for_another_size() {
    let pre = MediaDevice::new().unwrap();
    let t = Instant::now();
    assert!(warm_encoder_for(pre.device(), KEPT, FPS).unwrap());
    let warm = t.elapsed();
    let clip = Clip::new("other-size");
    let t = Instant::now();
    let w = VideoWriter::create(&clip.0, ZONE, FPS, pre.device()).unwrap();
    let made = t.elapsed();
    assert!(!w.reused());
    println!(
        "MEASURE writer case=other_size warm_ms={:.1} create_ms={:.1} kind={:?}",
        ms(warm),
        ms(made),
        w.kind()
    );
}

/// The same when the writer made ahead is for the zone's size.
#[test]
#[ignore = "measure: needs the GPU encoder"]
fn writer_when_the_one_kept_is_for_its_size() {
    let pre = MediaDevice::new().unwrap();
    let t = Instant::now();
    assert!(warm_encoder_for(pre.device(), ZONE, FPS).unwrap());
    let warm = t.elapsed();
    let clip = Clip::new("same-size");
    let t = Instant::now();
    let w = VideoWriter::create(&clip.0, ZONE, FPS, pre.device()).unwrap();
    let made = t.elapsed();
    assert!(w.reused());
    println!(
        "MEASURE writer case=same_size warm_ms={:.1} create_ms={:.1} kind={:?}",
        ms(warm),
        ms(made),
        w.kind()
    );
}

/// The helper's way since Core says what the selection records: the writer kept for the
/// recording before's size is made again for the zone before Start, then taken.
#[test]
#[ignore = "measure: needs the GPU encoder"]
fn writer_when_the_one_kept_is_made_again_for_the_selection() {
    let pre = MediaDevice::new().unwrap();
    let t = Instant::now();
    assert!(warm_encoder_for(pre.device(), KEPT, FPS).unwrap());
    let warm = t.elapsed();
    let t = Instant::now();
    assert!(warm_encoder_for(pre.device(), ZONE, FPS).unwrap());
    let again = t.elapsed();
    let clip = Clip::new("again");
    let t = Instant::now();
    let w = VideoWriter::create(&clip.0, ZONE, FPS, pre.device()).unwrap();
    let made = t.elapsed();
    assert!(w.reused());
    println!(
        "MEASURE writer case=made_again warm_ms={:.1} again_ms={:.1} create_ms={:.1} kind={:?}",
        ms(warm),
        ms(again),
        ms(made),
        w.kind()
    );
}

/// A 4K60 recording of generated busy frames, fed at their own times: the cost of each
/// frame on the frame thread and in the process, page faults, private memory and its growth,
/// then Stop (finish, then the in-place finish), opening the clip to its first frame, and two
/// trims (from a key frame, and off one). Seconds from `SNIP_MEASURE_SECONDS` (20).
#[test]
#[ignore = "measure: needs the GPU encoder, about 40 s"]
fn recording_at_4k60() {
    let seconds: u64 = std::env::var("SNIP_MEASURE_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let size = Size { w: 3840, h: 2160 };
    let pre = MediaDevice::new().unwrap();
    let device = pre.device();
    let frames: Vec<ID3D11Texture2D> = (0..8).map(|n| busy_texture(device, size, n)).collect();
    let sounds: Vec<Vec<f32>> = (0..60).map(sound).collect();
    let clip = Clip::new("rec-4k60");
    let t = Instant::now();
    let mut w = VideoWriter::create(&clip.0, size, FPS, device).unwrap();
    let create = t.elapsed();

    let total = seconds * u64::from(FPS);
    let warm_up = 2 * u64::from(FPS);
    let mut calls = Vec::with_capacity(total as usize);
    let (mut mem_start, mut faults_start, mut cpu_t0, mut cpu_p0) = (0.0, 0, 0.0, 0.0);
    let mut peak = 0.0f64;
    let start = Instant::now();
    for n in 0..total {
        let tt = time_of(n, FPS);
        let due = start + Duration::from_nanos(tt as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        if n == warm_up {
            (mem_start, faults_start) = memory();
            cpu_t0 = thread_cpu_ms();
            cpu_p0 = process_cpu_ms();
        }
        let frame = SourceFrame {
            texture: frames[(n % 8) as usize].clone(),
            capture_time: tt,
            content_size: size,
        };
        let c = Instant::now();
        w.write_frame(&frame, tt).unwrap();
        w.write_audio(&sounds[(n % 60) as usize], tt).unwrap();
        if n >= warm_up {
            calls.push(c.elapsed().as_secs_f64() * 1e6);
        }
        if n.is_multiple_of(u64::from(FPS)) {
            peak = peak.max(memory().0);
        }
    }
    let steady = (total - warm_up) as f64;
    let cpu_t = (thread_cpu_ms() - cpu_t0) / steady;
    let cpu_p = (process_cpu_ms() - cpu_p0) / steady;
    let (mem_end, faults_end) = memory();
    let dropped = w.dropped_busy();
    let t = Instant::now();
    let (finished, samples) = w.finish_counting();
    finished.unwrap();
    let finish = t.elapsed();
    let bytes = std::fs::metadata(&clip.0).map_or(0, |m| m.len());
    // The in-place finish flushes the file first: how much of it is that flush.
    let t = Instant::now();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&clip.0)
        .and_then(|f| f.sync_all())
        .unwrap();
    let flush = t.elapsed();
    let t = Instant::now();
    remux_to_plain(&clip.0, Duration::from_secs(60)).unwrap();
    let plain = t.elapsed();
    // What a plain copy of the file costs on this disk, for the trims below.
    let copy = Clip::new("copy");
    let t = Instant::now();
    std::fs::copy(&clip.0, &copy.0).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&copy.0)
        .and_then(|f| f.sync_all())
        .unwrap();
    let copied = t.elapsed();
    drop(copy);
    calls.sort_by(f64::total_cmp);
    println!(
        "MEASURE frames seconds={seconds} create_ms={:.1} call_us_p50={:.0} call_us_p99={:.0} call_us_max={:.0} \
         thread_cpu_ms_per_frame={cpu_t:.3} process_cpu_ms_per_frame={cpu_p:.3} faults_per_frame={:.1} \
         private_mb_start={mem_start:.1} private_mb_end={mem_end:.1} private_mb_peak={peak:.1} \
         growth_mb_per_min={:.2} dropped={dropped} samples={samples} mb={:.1}",
        ms(create),
        percentile(&calls, 0.5),
        percentile(&calls, 0.99),
        percentile(&calls, 1.0),
        f64::from(faults_end - faults_start) / steady,
        (mem_end - mem_start) / (steady / f64::from(FPS) / 60.0),
        bytes as f64 / 1_048_576.0,
    );
    println!(
        "MEASURE stop finish_ms={:.1} flush_ms={:.1} plain_ms={:.1} file_copy_ms={:.1}",
        ms(finish),
        ms(flush),
        ms(plain),
        ms(copied)
    );

    let t = Instant::now();
    let mut p = Player::open(&clip.0, device).unwrap();
    let opened = t.elapsed();
    p.set_muted(true);
    let first = loop {
        if p.frame().is_some() {
            break t.elapsed();
        }
        assert!(t.elapsed() < Duration::from_secs(10), "no first frame");
        std::thread::sleep(Duration::from_millis(1));
    };
    let frames_in = p.frames();
    drop(p);
    println!(
        "MEASURE open open_ms={:.1} first_frame_ms={:.1} frames={frames_in}",
        ms(opened),
        ms(first)
    );

    let last = frames_in - 1;
    for (name, first) in [
        ("key", u64::from(FPS) * 2),
        ("off_key", u64::from(FPS) * 2 + 17),
    ] {
        let dst = Clip::new(&format!("trim-{name}"));
        let t = Instant::now();
        let route = trim_by(&clip.0, TrimRange { first, last }, &dst.0, |_| true, true).unwrap();
        println!(
            "MEASURE trim case={name} ms={:.1} route={route:?} mb={:.1}",
            ms(t.elapsed()),
            std::fs::metadata(&dst.0).map_or(0, |m| m.len()) as f64 / 1_048_576.0
        );
    }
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

/// Trims of the kept 4K60 clip with frames left out ([`kept_still_screen_4k60_clip`]): cuts
/// off a key frame, encoded whole (as such clips were before) and by the smart trim in turn,
/// and one on the clip's start, each `SNIP_MEASURE_ROUNDS` times (3). Time, processor time
/// and route.
#[test]
#[ignore = "measure: needs the GPU encoder"]
fn trims_of_a_still_screen_4k60_clip() {
    let path = kept_still_screen_4k60_clip();
    let rounds: usize = std::env::var("SNIP_MEASURE_ROUNDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    // Frame numbers at the rate the clip is read at, from its stored frames and length.
    let stored = coded_frames(&path).unwrap();
    let (frames, length) = (stored.len(), stored.last().unwrap().time);
    let read_fps = (frames as f64 / (length as f64 / TICKS_PER_SECOND as f64)).round() as u64;
    let last = (length * read_fps as i64 / TICKS_PER_SECOND) as u64 - 2;
    let long = (read_fps * 2 + 17, last);
    let short = (read_fps * 6 + 31, read_fps * 12);
    let cases = [
        ("long_whole", long, false),
        ("long_smart", long, true),
        ("short_whole", short, false),
        ("short_smart", short, true),
        ("start", (0, read_fps * 9), true),
    ];
    println!(
        "MEASURE clip frames={frames} read_fps~{read_fps} mb={:.1}",
        std::fs::metadata(&path).unwrap().len() as f64 / 1_048_576.0
    );
    for round in 0..rounds {
        for (name, (first, last), smart) in cases {
            let dst = path.with_extension(format!("{name}.mp4"));
            let _ = std::fs::remove_file(&dst);
            let cpu0 = process_cpu_ms();
            let t = Instant::now();
            let route = trim_by(&path, TrimRange { first, last }, &dst, |_| true, smart);
            let took = t.elapsed();
            println!(
                "MEASURE trim round={round} case={name} ms={:.1} route={route:?} cpu_ms={:.0}",
                ms(took),
                process_cpu_ms() - cpu0,
            );
            let _ = std::fs::remove_file(&dst);
        }
    }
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

/// What the clip window leaves on its media device after closing, without a window: on the
/// kept clip (`SNIP_MEASURE_CLIP`), the player opened, its first frame, the trim strip's 12
/// frames at 120 px, 10 exact seeks, then all closed. `SNIP_MEASURE_GIVE_BACK` ([`give`])
/// says what is done after the strip (the clip still open) and after closing. Private memory
/// at each step, the seeks and the next open's time, `SNIP_MEASURE_ROUNDS` rounds (4) on one
/// device.
#[test]
#[ignore = "measure: needs the GPU decoder"]
fn what_a_closed_clip_leaves_on_the_media_device() {
    let path = kept_still_screen_4k60_clip();
    let rounds: usize = std::env::var("SNIP_MEASURE_ROUNDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(4);
    let give_back = std::env::var("SNIP_MEASURE_GIVE_BACK").unwrap_or_else(|_| "none".into());
    let media = MediaDevice::new().unwrap();
    let device = media.device();
    for round in 0..rounds {
        let before = memory().0;
        let t = Instant::now();
        let mut p = Player::open(&path, device).unwrap();
        let opened = t.elapsed();
        p.set_muted(true);
        let first = loop {
            if p.frame().is_some() {
                break t.elapsed();
            }
            assert!(t.elapsed() < Duration::from_secs(10), "no first frame");
            std::thread::sleep(Duration::from_millis(1));
        };
        let frames = p.frames();
        let open_mb = memory().0;
        let cells = 12u64;
        let wanted: Vec<u64> = (0..cells)
            .map(|i| ((2 * i + 1) * frames / (2 * cells)).min(frames - 1))
            .collect();
        let thumbs = strip_thumbnails(&path, device, &wanted, 120, &|| false).unwrap();
        // The clip stays open: what the strip left, and what a seek costs after it went.
        std::thread::sleep(Duration::from_millis(300));
        let strip_mb = memory().0;
        give(device, &give_back);
        std::thread::sleep(Duration::from_millis(300));
        let strip_given_mb = memory().0;
        let mut seeks = Vec::new();
        for i in 0..10u64 {
            let target = (i * 7 + 3) * frames / 73;
            let t = Instant::now();
            p.seek_frame(target);
            loop {
                let _ = p.frame();
                if p.frame_shown() == Some(target) && !p.frame_is_provisional() {
                    break;
                }
                assert!(t.elapsed() < Duration::from_secs(5), "seek to {target}");
                std::thread::sleep(Duration::from_micros(500));
            }
            seeks.push(ms(t.elapsed()));
        }
        let first_seek = seeks[0];
        seeks.sort_by(f64::total_cmp);
        let seeked_mb = memory().0;
        drop(p);
        drop(thumbs);
        std::thread::sleep(Duration::from_millis(300));
        let closed = memory().0;
        let t = Instant::now();
        give(device, &give_back);
        let give_ms = ms(t.elapsed());
        std::thread::sleep(Duration::from_millis(300));
        let after = memory().0;
        println!(
            "MEASURE closed round={round} give_back={give_back} open_ms={:.1} first_frame_ms={:.1} \
             private_mb_before={before:.1} open_mb={open_mb:.1} strip_mb={strip_mb:.1} \
             strip_given_mb={strip_given_mb:.1} first_seek_ms={first_seek:.1} \
             seek_ms_p50={:.1} seeked_mb={seeked_mb:.1} closed_mb={closed:.1} \
             given_back_mb={after:.1} give_ms={give_ms:.2}",
            ms(opened),
            ms(first),
            percentile(&seeks, 0.5),
        );
    }
}

/// What a finished recording leaves on the media device its review opens on: 5 s of 4K60,
/// the writer finished and gone, then what `trim` ([`give`]) gives back; `SNIP_MEASURE_ROUNDS`
/// recordings (2).
#[test]
#[ignore = "measure: needs the GPU encoder"]
fn what_a_recording_leaves_on_the_media_device() {
    let rounds: usize = std::env::var("SNIP_MEASURE_ROUNDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(2);
    let size = Size { w: 3840, h: 2160 };
    let media = MediaDevice::new().unwrap();
    let device = media.device();
    let frames: Vec<ID3D11Texture2D> = (0..4).map(|n| busy_texture(device, size, n)).collect();
    for round in 0..rounds {
        let out = Clip::new("measure-left");
        let before = memory().0;
        let mut w = VideoWriter::create(&out.0, size, FPS, device).unwrap();
        let start = Instant::now();
        for n in 0..300u64 {
            let t = time_of(n, FPS);
            let due = start + Duration::from_nanos(t as u64 * 100);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let frame = SourceFrame {
                texture: frames[(n % 4) as usize].clone(),
                capture_time: t,
                content_size: size,
            };
            w.write_frame(&frame, t).unwrap();
            w.write_audio(&sound(n % 60), t).unwrap();
        }
        let recording = memory().0;
        w.finish().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let finished = memory().0;
        give(device, "trim");
        std::thread::sleep(Duration::from_millis(300));
        println!(
            "MEASURE recorded round={round} private_mb_before={before:.1} \
             recording_mb={recording:.1} finished_mb={finished:.1} given_back_mb={:.1}",
            memory().0
        );
    }
}
