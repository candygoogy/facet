//! The video writer, the remux at Stop and the clip inspection, on clips made from the test
//! pattern's marks on the graphics card. No screen: the frames are generated.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_media::marks::{TONE_HZ, TONE_MS, draw_marks};
use snip_media::*;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const FPS: u8 = 60;
/// 540 is not a multiple of 16, so the encoder pads and the size must come from the aperture.
const SIZE: Size = Size { w: 960, h: 540 };
const RATE: usize = 48_000;
/// A key frame every second.
const KEY_EVERY: usize = FPS as usize;

/// A clip path in the scratch folder, deleted (with the remux's temporaries) when dropped.
struct Clip(PathBuf);

impl Clip {
    fn new(name: &str) -> Clip {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video"));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Clip(path)
    }

    /// Files the remux left beside the clip (`~<name>.<pid>-<n>.facet-tmp`).
    fn temporaries(&self) -> Vec<PathBuf> {
        let name = self.0.file_name().unwrap().to_string_lossy().into_owned();
        std::fs::read_dir(self.0.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .is_some_and(|f| f.to_string_lossy().starts_with(&format!("~{name}.")))
            })
            .collect()
    }
}

impl Drop for Clip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        for t in self.temporaries() {
            let _ = std::fs::remove_file(t);
        }
    }
}

/// The pattern's frame `n` on the graphics card: grey with the marks, stripe on each second's
/// first frame.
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
    // SAFETY: `desc` and `data` describe `bgra`, which outlives the call; the out pointer is
    // valid.
    unsafe {
        device
            .device()
            .CreateTexture2D(&desc, Some(&data), Some(&mut texture))
    }
    .unwrap();
    texture.unwrap()
}

/// Frame `n`'s share of the sound: the 1 kHz tone during each second's first `TONE_MS`.
fn sound_for(n: u64) -> Vec<f32> {
    let per_frame = RATE / usize::from(FPS);
    let tone = RATE * TONE_MS as usize / 1000;
    let first = n as usize * per_frame;
    let mut out = Vec::with_capacity(per_frame * 2);
    for i in first..first + per_frame {
        let in_second = i % RATE;
        let v = if in_second < tone {
            let phase = in_second as f32 * TONE_HZ as f32 / RATE as f32;
            0.5 * (phase * std::f32::consts::TAU).sin()
        } else {
            0.0
        };
        out.extend([v, v]);
    }
    out
}

/// Writes frames `0..total` (except those `skip` names) and the sound for all of them, each
/// at its own time as a source would give them; none may be dropped.
fn write(
    writer: &mut VideoWriter,
    device: &GraphicsDevice,
    total: u64,
    skip: impl Fn(u64) -> bool,
) {
    let start = Instant::now();
    for n in 0..total {
        let t = time_of(n, FPS);
        let due = start + Duration::from_nanos(t as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        if !skip(n) {
            let frame = SourceFrame {
                texture: pattern_texture(device, n),
                capture_time: t,
                content_size: SIZE,
            };
            writer.write_frame(&frame, t).unwrap();
        }
        writer.write_audio(&sound_for(n), t).unwrap();
    }
    assert_eq!(writer.dropped_busy(), 0);
}

fn assert_clean_two_seconds(r: &ClipReport, fragmented: bool) {
    assert_eq!(r.frames, 120, "{r:?}");
    assert_eq!(r.counter_gaps, 0, "{r:?}");
    assert_eq!(r.repeated, 0, "{r:?}");
    assert_eq!(r.size, SIZE, "{r:?}");
    assert!(
        (r.duration - 2 * TICKS_PER_SECOND).abs() <= frame_duration(FPS),
        "{r:?}"
    );
    assert!(r.has_audio, "{r:?}");
    assert!(
        r.worst_av_offset_ms.is_some_and(|o| o.abs() < 25.0),
        "{r:?}"
    );
    assert_eq!(r.coloured_pixels, 0, "{r:?}");
    assert_eq!(r.fragmented, fragmented, "{r:?}");
    // Each frame's time goes with its counter: frame n at time_of(n).
    assert_eq!(r.marks.0.len(), 120, "{r:?}");
    let off = r
        .marks
        .0
        .iter()
        .find(|&&(t, c)| c != Some(nearest_frame(t, FPS)));
    assert_eq!(off, None, "{r:?}");
}

/// Key frames every `KEY_EVERY` frames, each an IDR picture, and no other frame marked as one.
fn assert_key_frames(path: &Path) {
    let coded = coded_frames(path).unwrap();
    let keys: Vec<usize> = (0..coded.len()).filter(|&i| coded[i].key).collect();
    let idr: Vec<usize> = (0..coded.len()).filter(|&i| coded[i].idr()).collect();
    let want: Vec<usize> = (0..coded.len()).step_by(KEY_EVERY).collect();
    assert_eq!(keys, want, "key frames");
    assert_eq!(idr, want, "IDR frames");
}

/// Two seconds through `writer`, then the checks before and after the remux.
fn round_trip(clip: &Clip, mut writer: VideoWriter, device: &GraphicsDevice) {
    write(&mut writer, device, 120, |_| false);
    let deferred = match (FRAME_TIMING, writer.kind()) {
        (FrameTiming::Real, EncoderKind::Hardware) => 1,
        (FrameTiming::Real, EncoderKind::Software) => 2,
        (FrameTiming::Fixed, EncoderKind::Hardware) => 0,
        (FrameTiming::Fixed, EncoderKind::Software) => 1,
    };
    assert_eq!(writer.video_samples(), 120 - deferred);
    let (finished, submitted) = writer.finish_counting();
    finished.unwrap();
    assert_eq!(submitted, 120);
    let fragmented = inspect(&clip.0).unwrap();
    eprintln!("fragmented: {fragmented:?}");
    assert_clean_two_seconds(&fragmented, true);

    remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    let plain = inspect(&clip.0).unwrap();
    eprintln!("plain: {plain:?}");
    assert_clean_two_seconds(&plain, false);
    assert_key_frames(&clip.0);
    assert!(clip.temporaries().is_empty(), "{:?}", clip.temporaries());
}

#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn two_seconds_round_trip_and_remux() {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("round-trip");
    let writer = VideoWriter::create(&clip.0, SIZE, FPS, &device).unwrap();
    eprintln!("encoder: {:?}", writer.kind());
    round_trip(&clip, writer, &device);
}

#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn the_writer_loads_the_hardware_encoder_after_the_warm_up() {
    // On the pre-warm's own device, after the warm-up, as the prepare does.
    let pre = MediaDevice::new().unwrap();
    assert!(
        warm_encoder(pre.device()).unwrap(),
        "no hardware encoder to warm"
    );
    let clip = Clip::new("warm");
    let writer = VideoWriter::create(&clip.0, SIZE, FPS, pre.device()).unwrap();
    assert_eq!(writer.kind(), EncoderKind::Hardware);
    drop(writer);
    drop(pre);
}

/// A writer made ahead for the recording's size and rate is the recording's: no file before
/// the recording takes it, then a clip as clean as a new writer's, before and after the
/// remux. One per process (nextest): the writer made ahead is the process's.
#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn the_writer_made_ahead_is_taken_and_its_clip_plays() {
    let pre = MediaDevice::new().unwrap();
    assert!(warm_encoder_for(pre.device(), SIZE, FPS).unwrap());
    let clip = Clip::new("made-ahead");
    assert!(!clip.0.exists());
    let writer = VideoWriter::create(&clip.0, SIZE, FPS, pre.device()).unwrap();
    assert!(writer.reused());
    assert_eq!(writer.kind(), EncoderKind::Hardware);
    round_trip(&clip, writer, pre.device());
    // Taken once: the next recording makes its own.
    let other = Clip::new("made-ahead-2");
    let second = VideoWriter::create(&other.0, SIZE, FPS, pre.device()).unwrap();
    assert!(!second.reused());
}

/// One made ahead for another size is not used, and nothing is made ahead after a recording
/// made its writer.
#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn a_writer_made_ahead_for_another_size_is_not_used() {
    let pre = MediaDevice::new().unwrap();
    let other = Size { w: 1280, h: 720 };
    assert!(warm_encoder_for(pre.device(), other, FPS).unwrap());
    let clip = Clip::new("ahead-other");
    let writer = VideoWriter::create(&clip.0, SIZE, FPS, pre.device()).unwrap();
    assert!(!writer.reused());
    drop(writer);
    assert!(!warm_encoder_for(pre.device(), SIZE, FPS).unwrap());
    let again = Clip::new("ahead-late");
    assert!(
        !VideoWriter::create(&again.0, SIZE, FPS, pre.device())
            .unwrap()
            .reused()
    );
}

/// A writer kept for the recording before's size is made again for the size the selection
/// records (Core says so before Start), and the recording takes that one: its clip plays as
/// a new writer's. One per process (nextest): the writer made ahead is the process's.
#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn a_writer_kept_for_another_size_is_made_again_for_the_selection_and_taken() {
    let pre = MediaDevice::new().unwrap();
    let before = Size { w: 1280, h: 720 };
    assert!(warm_encoder_for(pre.device(), before, FPS).unwrap());
    // Told the same size again: nothing is made.
    assert!(!warm_encoder_for(pre.device(), before, FPS).unwrap());
    assert!(
        warm_encoder_for(pre.device(), SIZE, FPS).unwrap(),
        "the writer kept for {before:?} is not made again for {SIZE:?}"
    );
    let clip = Clip::new("made-again");
    assert!(!clip.0.exists());
    let writer = VideoWriter::create(&clip.0, SIZE, FPS, pre.device()).unwrap();
    assert!(writer.reused());
    assert_eq!(writer.kind(), EncoderKind::Hardware);
    round_trip(&clip, writer, pre.device());
}

#[test]
#[ignore = "media: needs the GPU video processor and takes over 2 s; run with --ignored"]
fn software_encoder_when_hardware_is_unavailable() {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("software");
    let writer = VideoWriter::create_without_hardware(&clip.0, SIZE, FPS, &device).unwrap();
    assert_eq!(writer.kind(), EncoderKind::Software);
    round_trip(&clip, writer, &device);
}

#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn left_out_frames_are_counter_gaps() {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("gaps");
    let mut writer = VideoWriter::create(&clip.0, SIZE, FPS, &device).unwrap();
    write(&mut writer, &device, 130, |n| (50..60).contains(&n));
    writer.finish().unwrap();
    let r = inspect(&clip.0).unwrap();
    assert_eq!(r.frames, 120, "{r:?}");
    assert_eq!(r.counter_gaps, 10, "{r:?}");
}

#[test]
#[ignore = "media: needs the GPU video processor and takes over 2 s; run with --ignored"]
fn the_software_encoder_s_late_read_back_keeps_left_out_frames_as_gaps() {
    // Software frames are read back with the next frame: the gaps and the last frame
    // (read back at the finish) must still land where they belong.
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("software-gaps");
    let mut writer = VideoWriter::create_without_hardware(&clip.0, SIZE, FPS, &device).unwrap();
    write(&mut writer, &device, 130, |n| (50..60).contains(&n));
    writer.finish().unwrap();
    let r = inspect(&clip.0).unwrap();
    assert_eq!(r.frames, 120, "{r:?}");
    assert_eq!(r.counter_gaps, 10, "{r:?}");
}

#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn writer_dropped_without_finish_leaves_a_clip() {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new("crash");
    let mut writer = VideoWriter::create(&clip.0, SIZE, FPS, &device).unwrap();
    write(&mut writer, &device, 240, |_| false);
    drop(writer);
    let r = inspect(&clip.0).unwrap();
    eprintln!("after a crash: {r:?}");
    assert!(r.frames > 0, "{r:?}");
    assert!(r.fragmented, "{r:?}");
}

#[test]
fn remux_past_its_time_keeps_the_file() {
    let clip = Clip::new("remux-timeout");
    let bytes = b"not really a clip, but the remux gives up before it reads anything".to_vec();
    std::fs::write(&clip.0, &bytes).unwrap();
    assert!(remux_to_plain(&clip.0, Duration::ZERO).is_err());
    assert_eq!(std::fs::read(&clip.0).unwrap(), bytes);
    assert!(clip.temporaries().is_empty(), "{:?}", clip.temporaries());
}

/// Solid-colour texture of `size` on `device`, varying by frame `n`, for small-size tests.
fn small_texture(device: &GraphicsDevice, size: Size, n: u64) -> ID3D11Texture2D {
    let stride = size.w as usize * 4;
    let mut bgra = vec![0u8; stride * size.h as usize];
    for y in 0..size.h as usize {
        for x in 0..size.w as usize {
            let at = y * stride + x * 4;
            bgra[at] = ((x as u64 * 4 + n * 3) & 0xff) as u8;
            bgra[at + 1] = ((y as u64 * 4 + n * 5) & 0xff) as u8;
            bgra[at + 2] = 180;
            bgra[at + 3] = 255;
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
    // SAFETY: `desc` and `data` describe `bgra`, which outlives the call; the out pointer is
    // valid.
    unsafe {
        device
            .device()
            .CreateTexture2D(&desc, Some(&data), Some(&mut texture))
    }
    .unwrap();
    texture.unwrap()
}

#[test]
#[ignore = "media: needs the GPU video processor; run with --ignored"]
fn small_zones_use_software_and_decode_thumbnail_and_play() {
    let pre = MediaDevice::new().unwrap();
    let device = pre.device();
    let sizes = [
        Size { w: 48, h: 48 },
        Size { w: 50, h: 48 },
        Size { w: 48, h: 50 },
        Size { w: 96, h: 48 },
    ];
    // Pre-warm must skip hardware for all four small sizes while the process-wide warm slot
    // is still open (the first VideoWriter::create closes it).
    for size in sizes {
        assert!(
            !warm_encoder_for(device, size, FPS).unwrap(),
            "warm_encoder_for({size:?}) should skip hardware"
        );
    }
    for size in sizes {
        let clip = Clip::new(&format!("small-{}x{}", size.w, size.h));
        let mut writer = VideoWriter::create(&clip.0, size, FPS, device).unwrap();
        assert_eq!(writer.kind(), EncoderKind::Software, "{size:?}");
        assert!(!writer.reused(), "{size:?}");
        let start = Instant::now();
        let total = 60u64;
        for n in 0..total {
            let t = time_of(n, FPS);
            let due = start + Duration::from_nanos(t as u64 * 100);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let frame = SourceFrame {
                texture: small_texture(device, size, n),
                capture_time: t,
                content_size: size,
            };
            writer.write_frame(&frame, t).unwrap();
            writer.write_audio(&sound_for(n), t).unwrap();
        }
        assert_eq!(writer.dropped_busy(), 0, "{size:?}");
        writer.finish().unwrap();

        let frag = inspect(&clip.0).unwrap();
        eprintln!("small {}x{} fragmented: {frag:?}", size.w, size.h);
        assert_eq!(frag.frames, total, "{size:?}: {frag:?}");
        assert_eq!(frag.size, size, "{size:?}: {frag:?}");
        assert!(frag.has_audio, "{size:?}: {frag:?}");
        assert!(frag.fragmented, "{size:?}: {frag:?}");

        remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
        let plain = inspect(&clip.0).unwrap();
        eprintln!("small {}x{} plain: {plain:?}", size.w, size.h);
        assert_eq!(plain.frames, total, "{size:?}: {plain:?}");
        assert_eq!(plain.size, size, "{size:?}: {plain:?}");
        assert!(plain.has_audio, "{size:?}: {plain:?}");
        assert!(!plain.fragmented, "{size:?}: {plain:?}");

        // Trim-strip thumbnail path (MF IMFSourceReader + DXGI + NV12 -> VideoProcessorBlt -> BGRA).
        let thumbs = strip_thumbnails(&clip.0, device, &[0, 30, 59], 48, &|| false).unwrap();
        eprintln!(
            "small {}x{} strip_thumbnails: {} thumbs, size={:?}",
            size.w,
            size.h,
            thumbs.len(),
            thumbs[0].size
        );
        assert_eq!(thumbs.len(), 3, "{size:?}");
        for b in &thumbs {
            assert_eq!(b.size.h, 48, "{size:?}");
            assert!(b.size.w >= 1, "{size:?}");
            assert!(
                b.bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 255),
                "{size:?}: thumbnail pixels must be opaque"
            );
        }

        // Clip window playback path (IMFMediaEngine in frame-server mode).
        let mut player = Player::open(&clip.0, device).unwrap();
        assert_eq!(player.size(), size, "{size:?}");
        let wait_start = Instant::now();
        let frame_tex = loop {
            if let Some(f) = player.frame() {
                break f.clone();
            }
            assert!(
                wait_start.elapsed() < Duration::from_secs(5),
                "{size:?}: Player delivered no frame within 5 s"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: plain getter on a live texture.
        unsafe { frame_tex.GetDesc(&mut desc) };
        eprintln!(
            "small {}x{} player: native={:?}, frame={}x{}, frames={}",
            size.w,
            size.h,
            player.size(),
            desc.Width,
            desc.Height,
            player.frames()
        );
        assert_eq!((desc.Width, desc.Height), (size.w, size.h), "{size:?}");
    }
}

/// Priming a large hardware warm writer and then recording a small clip must not reuse
/// the large writer and must discard it (closing the slot rather than leaking it).
/// One per process (nextest): the writer made ahead is the process's.
#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn a_large_warm_writer_is_discarded_when_recording_a_small_clip() {
    let pre = MediaDevice::new().unwrap();
    let device = pre.device();
    assert!(
        warm_encoder_for(device, SIZE, FPS).unwrap(),
        "expected a hardware encoder to warm for {SIZE:?}"
    );

    let small = Size { w: 96, h: 48 };
    let clip = Clip::new("small-after-large-warm");
    let mut writer = VideoWriter::create(&clip.0, small, FPS, device).unwrap();
    assert_eq!(writer.kind(), EncoderKind::Software);
    assert!(!writer.reused());

    let start = Instant::now();
    let total = 30u64;
    for n in 0..total {
        let t = time_of(n, FPS);
        let due = start + Duration::from_nanos(t as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let frame = SourceFrame {
            texture: small_texture(device, small, n),
            capture_time: t,
            content_size: small,
        };
        writer.write_frame(&frame, t).unwrap();
        writer.write_audio(&sound_for(n), t).unwrap();
    }
    assert_eq!(writer.dropped_busy(), 0);
    writer.finish().unwrap();

    let report = inspect(&clip.0).unwrap();
    assert_eq!(report.frames, total, "{report:?}");
    assert_eq!(report.size, small, "{report:?}");
    assert!(report.has_audio, "{report:?}");
    assert!(report.fragmented, "{report:?}");

    // The slot must now be closed and the primed large writer discarded (not leaked in
    // the warm slot for a later large recording to pick up).
    assert!(!warm_encoder_for(device, SIZE, FPS).unwrap());
    let large_clip = Clip::new("large-after-small-warm-check");
    let large_writer = VideoWriter::create(&large_clip.0, SIZE, FPS, device).unwrap();
    assert!(
        !large_writer.reused(),
        "primed large writer must have been discarded by the small recording"
    );
}
