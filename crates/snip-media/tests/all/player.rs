//! The player in frame-server mode, offscreen: no window, no screen. Clips are made from the
//! test pattern's marks with `VideoWriter` (a silent sound track, played muted); each frame
//! the player gives is read back from the graphics card and its counter checked.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_media::marks::{MARKS_MIN, draw_marks, read_counter};
use snip_media::*;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const FPS: u8 = 60;
const SIZE: Size = Size { w: 960, h: 540 };
const TOTAL: u64 = 600;
const WAIT: Duration = Duration::from_secs(5);

/// A clip path in the scratch folder, deleted (with the remux's temporaries) when dropped.
struct Clip(PathBuf);

impl Clip {
    fn new(name: &str) -> Clip {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video"));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("player-{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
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

/// The pattern's frame `n` on the graphics card.
fn pattern_texture(device: &GraphicsDevice, n: u64) -> ID3D11Texture2D {
    let stride = SIZE.w as usize * 4;
    let mut bgra = vec![128u8; stride * SIZE.h as usize];
    draw_marks(&mut bgra, stride, SIZE, n, n.is_multiple_of(u64::from(FPS)));
    let desc = D3D11_TEXTURE2D_DESC {
        Width: SIZE.w,
        Height: SIZE.h,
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

/// A 10 s 60 fps clip of the pattern with a silent sound track: the fragmented file as
/// written, or remuxed to a plain MP4 as at Stop.
fn make_clip(device: &GraphicsDevice, remux: bool) -> Clip {
    let clip = Clip::new(if remux { "plain" } else { "fragmented" });
    let mut writer = VideoWriter::create(&clip.0, SIZE, FPS, device).unwrap();
    let silence = vec![0.0f32; AUDIO_RATE as usize / usize::from(FPS) * 2];
    let start = Instant::now();
    for n in 0..TOTAL {
        let t = time_of(n, FPS);
        let due = start + Duration::from_nanos(t as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let frame = SourceFrame {
            texture: pattern_texture(device, n),
            capture_time: t,
            content_size: SIZE,
        };
        writer.write_frame(&frame, t).unwrap();
        writer.write_audio(&silence, t).unwrap();
    }
    assert_eq!(writer.dropped_busy(), 0);
    writer.finish().unwrap();
    if remux {
        remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    }
    clip
}

/// The counter on `texture`, read back from the graphics card.
fn counter(device: &GraphicsDevice, texture: &ID3D11Texture2D) -> Option<u64> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: the out pointer is valid.
    unsafe { texture.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;
    let mut staging = None;
    // SAFETY: `desc` is a valid staging description; the out pointer is valid.
    unsafe {
        device
            .device()
            .CreateTexture2D(&desc, None, Some(&mut staging))
    }
    .unwrap();
    let staging = staging.unwrap();
    // SAFETY: both textures are on this device with the same size and format; the mapping is
    // read within its pitch and rows, then unmapped.
    unsafe {
        let ctx = device.device().GetImmediateContext().unwrap();
        ctx.CopyResource(&staging, texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .unwrap();
        let stride = mapped.RowPitch as usize;
        let rows =
            std::slice::from_raw_parts(mapped.pData.cast::<u8>(), stride * MARKS_MIN.h as usize);
        let n = read_counter(rows, stride);
        ctx.Unmap(&staging, 0);
        n
    }
}

/// The next frame the player gives, within `WAIT`.
fn next_frame(player: &mut Player) -> ID3D11Texture2D {
    let start = Instant::now();
    loop {
        if let Some(t) = player.frame() {
            return t.clone();
        }
        assert!(start.elapsed() < WAIT, "no frame within {WAIT:?}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn seek_exact(player: &mut Player, device: &GraphicsDevice, n: u64) {
    let start = Instant::now();
    player.seek_frame(n);
    let t = next_frame(player);
    let took = start.elapsed();
    assert_eq!(counter(device, &t), Some(n), "seek to {n} ({took:?})");
    assert_eq!(player.position_frame(), n);
    eprintln!("seek {n}: {took:?}");
}

/// 20 frames of the clip, the same each run.
fn random_frames() -> Vec<u64> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    (0..20)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % TOTAL
        })
        .collect()
}

fn seeks_are_exact(player: &mut Player, device: &GraphicsDevice) {
    seek_exact(player, device, 137);
    for n in random_frames() {
        seek_exact(player, device, n);
    }
}

/// Key frames every second, each an IDR picture and no other frame marked as one; a seek
/// to a quarter into a frame starts decoding on an IDR picture at most a key interval before
/// it and decodes that frame. Fixed pseudo-random frames, plus ones the player once got
/// wrong.
fn container_seeks_land_on_key_frames(path: &Path) {
    let key_every = usize::from(FPS);
    let coded = coded_frames(path).unwrap();
    let keys: Vec<usize> = (0..coded.len()).filter(|&i| coded[i].key).collect();
    let idr: Vec<usize> = (0..coded.len()).filter(|&i| coded[i].idr()).collect();
    let want: Vec<usize> = (0..coded.len()).step_by(key_every).collect();
    assert_eq!(keys, want, "key frames");
    assert_eq!(idr, want, "IDR frames");
    let mut frames = vec![137u64, 465, 30, 19, 59, 0, 599];
    let mut x = 0x2545_f491u64;
    for _ in 0..20 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        frames.push(x % TOTAL);
    }
    let times: Vec<Ticks> = frames
        .iter()
        .map(|&n| time_of(n, FPS) + frame_duration(FPS) / 4)
        .collect();
    let landings: Vec<Option<CodedFrame>> = times
        .iter()
        .map(|&t| seek_landing(path, t).unwrap())
        .collect();
    let bad: Vec<(u64, &Option<CodedFrame>)> = frames
        .iter()
        .zip(&times)
        .zip(&landings)
        .filter(|((_, t), l)| {
            !l.as_ref().is_some_and(|l| {
                l.idr() && l.time <= **t && **t - l.time < key_every as i64 * frame_duration(FPS)
            })
        })
        .map(|((n, _), l)| (*n, l))
        .collect();
    assert!(bad.is_empty(), "(asked, landed on): {bad:?}");
    let wrong: Vec<(u64, Option<u64>)> = frames
        .iter()
        .zip(&times)
        .map(|(&n, &t)| (n, counter_at(path, t).unwrap()))
        .filter(|(n, shown)| *shown != Some(*n))
        .collect();
    assert!(wrong.is_empty(), "(asked, shown): {wrong:?}");
}

#[test]
#[ignore = "media: needs the GPU's video engine"]
fn player_is_frame_exact() {
    let device = GraphicsDevice::new().unwrap();
    let clip = make_clip(&device, true);

    let mut p = Player::open(&clip.0, &device).unwrap();
    p.set_muted(true);
    assert_eq!(p.frames(), TOTAL);
    assert_eq!(p.fps(), FPS);
    assert_eq!(p.size(), SIZE);
    assert!(
        (p.duration() - 10 * TICKS_PER_SECOND).abs() <= frame_duration(FPS),
        "{}",
        p.duration()
    );
    // The first frame shows at once, paused.
    let first = next_frame(&mut p);
    assert_eq!(counter(&device, &first), Some(0));
    assert!(!p.is_playing());

    seeks_are_exact(&mut p, &device);

    // Two seconds of playing from the start.
    seek_exact(&mut p, &device, 0);
    let woken = p.wakeups();
    p.play();
    assert!(p.is_playing());
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        let _ = p.frame();
        std::thread::sleep(Duration::from_millis(2));
    }
    let at = p.position();
    eprintln!(
        "after 2 s: {at} ticks, frame {}, worker wakeups {}/s",
        p.position_frame(),
        (p.wakeups() - woken) / 2
    );
    assert!(
        (at - 2 * TICKS_PER_SECOND).abs() <= TICKS_PER_SECOND / 10,
        "{at}"
    );
    // A seek while playing gives exactly the frame sought, and playing goes on.
    seek_exact(&mut p, &device, 300);
    assert!(p.is_playing());
    p.pause();

    // Play pressed during a seek (45 needs stepping on clips with the encoder's
    // extra key frame at 18): the first frame is the goal, then frames go on from it.
    p.seek_frame(45);
    // Into the stepping (it lands on 0 and steps 45 frames in some 50 ms).
    std::thread::sleep(Duration::from_millis(20));
    p.play();
    let mut seen = vec![counter(&device, &next_frame(&mut p))];
    for _ in 0..3 {
        seen.push(counter(&device, &next_frame(&mut p)));
    }
    p.pause();
    eprintln!("play after seek: {seen:?}");
    assert_eq!(seen[0], Some(45), "{seen:?}");
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");

    // A loop range: nothing outside it shows.
    p.set_loop_range(Some(TrimRange {
        first: 100,
        last: 160,
    }));
    p.play();
    let start = Instant::now();
    let (mut shown, mut wraps, mut before) = (0u32, 0u32, None);
    while start.elapsed() < Duration::from_secs(3) {
        if let Some(t) = p.frame() {
            let t = t.clone();
            let c = counter(&device, &t).expect("unreadable frame");
            assert!((100..=160).contains(&c), "frame {c} outside the loop");
            if before.is_some_and(|b| c < b) {
                wraps += 1;
            }
            before = Some(c);
            shown += 1;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    p.pause();
    eprintln!("loop: {shown} frames, {wraps} wraps");
    assert!(shown >= 60, "{shown}");
    assert!(wraps >= 2, "{wraps}");
}

/// A fragmented file (a crash's leftover; every Stop remuxes) does not seek exactly as it
/// is: its fragments start on P-frames, so the clip window remuxes it before playing it.
/// Once remuxed it has an IDR key frame each second, each seek lands on one at most a key
/// interval before the frame, the decoded frame is the one asked for, and the player seeks
/// exactly. Also the time from opening to the first frame (provisional: a run at lower
/// priority).
#[test]
#[ignore = "media: needs the GPU's video engine"]
fn fragmented_clip_once_remuxed_seeks_exactly() {
    let device = GraphicsDevice::new().unwrap();
    let clip = make_clip(&device, false);
    assert!(clip_is_fragmented(&clip.0).unwrap());
    let remux = Instant::now();
    remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    eprintln!("remux of a 10 s clip: {:?}", remux.elapsed());
    assert!(!clip_is_fragmented(&clip.0).unwrap());
    container_seeks_land_on_key_frames(&clip.0);
    let opened = Instant::now();
    let mut p = Player::open(&clip.0, &device).unwrap();
    p.set_muted(true);
    let first = next_frame(&mut p);
    let took = opened.elapsed();
    eprintln!("open to first frame: {took:?}");
    assert_eq!(counter(&device, &first), Some(0));
    assert!(took < Duration::from_millis(500), "{took:?}");
    seeks_are_exact(&mut p, &device);
}

/// Frames left out of the uneven clip (a still screen), and frames stored 3/8 of a frame
/// late (real timing). All before the first GOP's 18th frame, so every seek is a direct one.
const GAPS: [u64; 3] = [5, 9, 10];
const LATE: [u64; 3] = [3, 7, 12];

/// A 2 s 60 fps clip with uneven frame times, remuxed: frame `n` holds counter `n`, at
/// `time_of(n)` (3/8 of a frame later for `LATE`), none for `GAPS`.
fn make_uneven_clip(device: &GraphicsDevice) -> Clip {
    let clip = Clip::new("uneven");
    let mut writer = VideoWriter::create(&clip.0, SIZE, FPS, device).unwrap();
    let silence = vec![0.0f32; AUDIO_RATE as usize / usize::from(FPS) * 2];
    let start = Instant::now();
    for n in 0..u64::from(FPS) * 2 {
        let late = if LATE.contains(&n) {
            frame_duration(FPS) * 3 / 8
        } else {
            0
        };
        let t = time_of(n, FPS) + late;
        let due = start + Duration::from_nanos(t as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        if !GAPS.contains(&n) {
            let frame = SourceFrame {
                texture: pattern_texture(device, n),
                capture_time: t,
                content_size: SIZE,
            };
            writer.write_frame(&frame, t).unwrap();
        }
        writer.write_audio(&silence, time_of(n, FPS)).unwrap();
    }
    writer.finish().unwrap();
    remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    clip
}

/// With uneven frame times a seek to frame `n` shows the frame trim keeps as frame `n`: the
/// last one stored with a number at most `n` (the one before a gap, a late one itself).
#[test]
#[ignore = "media: needs the GPU's video engine"]
fn uneven_clip_seeks_show_the_frame_trim_keeps() {
    let device = GraphicsDevice::new().unwrap();
    let clip = make_uneven_clip(&device);
    let mut p = Player::open(&clip.0, &device).unwrap();
    p.set_muted(true);
    assert_eq!(counter(&device, &next_frame(&mut p)), Some(0));
    for goal in [3u64, 5, 7, 9, 10, 12, 15, 2] {
        let kept = (0..=goal).rev().find(|n| !GAPS.contains(n));
        p.seek_frame(goal);
        let t = next_frame(&mut p);
        assert_eq!(counter(&device, &t), kept, "seek to {goal}");
        assert_eq!(p.position_frame(), goal);
    }
}

/// Takes the player's frames for `d`, as the clip window does: the counter of the last one.
fn pump(
    p: &mut Player,
    device: &GraphicsDevice,
    d: Duration,
    mut last: Option<u64>,
) -> Option<u64> {
    let start = Instant::now();
    while start.elapsed() < d {
        if let Some(t) = p.frame() {
            let t = t.clone();
            last = counter(device, &t);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    last
}

/// The counter of the frame `n` once the player gives it within 2 s, else of the last frame
/// it gave; and how long that took.
fn wait_for(p: &mut Player, device: &GraphicsDevice, n: u64) -> (Option<u64>, Duration) {
    let start = Instant::now();
    let mut got = None;
    while start.elapsed() < Duration::from_secs(2) && got != Some(n) {
        if let Some(t) = p.frame() {
            let t = t.clone();
            got = counter(device, &t);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    (got, start.elapsed())
}

/// The clip window's step test, offscreen (2026-12-04): played 500 ms, paused, and 200 ms on
/// a step to the next frame. Paused from playing, the engine dropped every seek (`SEEKED` at
/// once, its time unmoved, no frame): 9 runs in 12 kept the old frame. Each step shows
/// exactly the next frame, and a seek after it lands too.
#[test]
#[ignore = "media: needs the GPU's video engine"]
fn a_step_after_playing_and_pausing_shows_the_next_frame() {
    let device = GraphicsDevice::new().unwrap();
    let clip = make_clip(&device, true);
    let mut failed = Vec::new();
    let mut slowest = Duration::ZERO;
    for run in 0..12 {
        let mut p = Player::open(&clip.0, &device).unwrap();
        let first = counter(&device, &next_frame(&mut p));
        assert_eq!(first, Some(0));
        p.play();
        let last = pump(&mut p, &device, Duration::from_millis(500), first);
        p.pause();
        let before = pump(&mut p, &device, Duration::from_millis(200), last).unwrap();
        p.seek_frame(before + 1);
        let (stepped, took) = wait_for(&mut p, &device, before + 1);
        slowest = slowest.max(took);
        p.seek_frame(before + 6);
        let (then, _) = wait_for(&mut p, &device, before + 6);
        if stepped != Some(before + 1) || then != Some(before + 6) {
            failed.push((run, before, stepped, then));
        }
    }
    eprintln!("slowest step: {slowest:?}");
    assert!(
        failed.is_empty(),
        "(run, paused on, after the step, after a seek 5 on): {failed:?}"
    );
}

/// Paused from playing, every picture the player gives is the frame it says, and it stays put:
/// the clip window's desktop test found the picture one frame ahead of the playhead
/// (2026-12-24), for half a second after about every second pause.
#[test]
#[ignore = "media: needs the GPU's video engine"]
fn a_pause_never_shows_another_frame_than_it_says() {
    let device = GraphicsDevice::new().unwrap();
    let clip = make_clip(&device, true);
    let mut wrong = Vec::new();
    for run in 0..12 {
        let mut p = Player::open(&clip.0, &device).unwrap();
        p.set_muted(true);
        let first = counter(&device, &next_frame(&mut p));
        p.play();
        // A different moment of a frame each time.
        pump(&mut p, &device, Duration::from_millis(300 + run * 3), first);
        p.pause();
        let paused = Instant::now();
        while paused.elapsed() < Duration::from_millis(700) {
            if let Some(t) = p.frame() {
                let t = t.clone();
                let (picture, says) = (counter(&device, &t), p.frame_shown());
                if picture != says {
                    wrong.push((run, paused.elapsed().as_millis(), picture, says));
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(p.frame_shown(), Some(p.position_frame()), "run {run}");
        assert!(!p.frame_is_provisional(), "run {run}: not settled");
    }
    assert!(
        wrong.is_empty(),
        "(run, ms after the pause, picture, the frame it was given as): {wrong:?}"
    );
}

#[test]
#[ignore = "media: needs the GPU's video engine"]
fn open_isolated_delivers_frames_to_separate_display_device() {
    let display = GraphicsDevice::new().unwrap();
    let clip = make_clip(&display, true);
    let mut p = Player::open_isolated(
        &clip.0,
        Some(media_device().unwrap().device()),
        display.device(),
    )
    .unwrap();
    p.set_muted(true);
    let first = next_frame(&mut p);
    assert_eq!(counter(&display, &first), Some(0));
    seek_exact(&mut p, &display, 120);
    seek_exact(&mut p, &display, 137);
    seek_exact(&mut p, &display, 240);
    p.play();
    let advanced = pump(&mut p, &display, Duration::from_millis(300), Some(240));
    p.pause();
    assert!(advanced.is_some_and(|n| n > 240), "advanced: {advanced:?}");
}
