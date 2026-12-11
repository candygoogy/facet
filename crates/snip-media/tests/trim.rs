//! Frame-exact trim, on a 10 s 60 fps clip of the test pattern's marks (counter, stripe and
//! tone) made with the video writer and remuxed. No screen: the frames are generated.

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
const SIZE: Size = Size { w: 960, h: 540 };
const RATE: usize = 48_000;
const FRAMES: u64 = 600;
/// Frames of the short clip the refusal tests use (1 s).
const SHORT: u64 = 60;

/// A file in the scratch folder, deleted (with any temporaries beside it) when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video"));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Scratch(path)
    }

    /// Files a job left beside this one (`~<name>.<pid>-<n>.facet-tmp`).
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

    /// Neither the file nor a temporary of it exists.
    fn assert_absent(&self) {
        assert!(!self.0.exists(), "{} exists", self.0.display());
        assert!(self.temporaries().is_empty(), "{:?}", self.temporaries());
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        for t in self.temporaries() {
            let _ = std::fs::remove_file(t);
        }
    }
}

/// The pattern's frame `n` on the graphics card: grey with the marks, stripe on each second's
/// first frame.
fn pattern_texture(device: &GraphicsDevice, size: Size, n: u64) -> ID3D11Texture2D {
    let stride = size.w as usize * 4;
    let mut bgra = vec![128u8; stride * size.h as usize];
    draw_marks(&mut bgra, stride, size, n, n.is_multiple_of(u64::from(FPS)));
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

/// A counter clip of `frames` frames (the 10 s clip: `FRAMES`), each at its own time, with
/// sound, remuxed to a plain MP4.
fn counter_clip(name: &str, frames: u64) -> Scratch {
    counter_clip_sized(name, SIZE, frames)
}

fn counter_clip_sized(name: &str, size: Size, frames: u64) -> Scratch {
    let clip = Scratch::new(name);
    let device = GraphicsDevice::new().unwrap();
    let mut writer = VideoWriter::create(&clip.0, size, FPS, &device).unwrap();
    let start = Instant::now();
    for n in 0..frames {
        let t = time_of(n, FPS);
        let due = start + Duration::from_nanos(t as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let frame = SourceFrame {
            texture: pattern_texture(&device, size, n),
            capture_time: t,
            content_size: size,
        };
        writer.write_frame(&frame, t).unwrap();
        writer.write_audio(&sound_for(n), t).unwrap();
    }
    assert_eq!(writer.dropped_busy(), 0);
    writer.finish().unwrap();
    remux_to_plain(&clip.0, Duration::from_secs(30)).unwrap();
    clip
}

#[test]
#[ignore = "media: encodes; run with --ignored"]
fn trim_is_exact_to_the_frame() {
    let src = counter_clip("trim-src-exact", FRAMES);
    let dst = Scratch::new("trim-dst-exact");
    let started = Instant::now();
    trim(
        &src.0,
        TrimRange {
            first: 137,
            last: 502,
        },
        &dst.0,
        |_| true,
    )
    .unwrap();
    eprintln!("trim took {:?}", started.elapsed());
    let r = inspect(&dst.0).unwrap();
    eprintln!("trimmed: {r:?}");
    assert_eq!(r.frames, 366, "{r:?}");
    assert_eq!(r.first_counter, Some(137), "{r:?}");
    assert_eq!(r.last_counter, Some(502), "{r:?}");
    assert_eq!(r.counter_gaps, 0, "{r:?}");
    assert_eq!(r.repeated, 0, "{r:?}");
    assert_eq!(r.size, SIZE, "{r:?}");
    assert!(!r.fragmented, "{r:?}");
    assert!(r.has_audio, "{r:?}");
    assert!(
        r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
        "{r:?}"
    );
    assert!(dst.temporaries().is_empty(), "{:?}", dst.temporaries());
}

#[test]
#[ignore = "media: encodes; run with --ignored"]
fn whole_range_reproduces_the_length() {
    let src = counter_clip("trim-src-whole", FRAMES);
    let dst = Scratch::new("trim-dst-whole");
    trim(
        &src.0,
        TrimRange {
            first: 0,
            last: 599,
        },
        &dst.0,
        |_| true,
    )
    .unwrap();
    let r = inspect(&dst.0).unwrap();
    eprintln!("trimmed: {r:?}");
    assert_eq!(r.frames, 600, "{r:?}");
    assert_eq!(r.first_counter, Some(0), "{r:?}");
    assert_eq!(r.last_counter, Some(599), "{r:?}");
    assert_eq!(r.counter_gaps, 0, "{r:?}");
}

/// A single frame is too short; a range past the clip's end is refused. Neither leaves a
/// file.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn short_and_invalid_ranges_are_refused() {
    let src = counter_clip("trim-src-refused", SHORT);
    let dst = Scratch::new("trim-dst-refused");
    let r = trim(
        &src.0,
        TrimRange {
            first: 10,
            last: 10,
        },
        &dst.0,
        |_| true,
    );
    assert!(matches!(r, Err(MediaError::TooShort)), "{r:?}");
    dst.assert_absent();
    let r = trim(
        &src.0,
        TrimRange {
            first: 50,
            last: 70,
        },
        &dst.0,
        |_| true,
    );
    assert!(r.is_err(), "{r:?}");
    dst.assert_absent();
}

#[test]
#[ignore = "media: encodes; run with --ignored"]
fn cancel_leaves_no_file() {
    let src = counter_clip("trim-src-cancel", FRAMES);
    let dst = Scratch::new("trim-dst-cancel");
    let r = trim(
        &src.0,
        TrimRange {
            first: 0,
            last: 599,
        },
        &dst.0,
        |p| p < 0.5,
    );
    assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
    dst.assert_absent();
}

#[test]
fn trimmed_name_inserts_before_the_extension() {
    assert_eq!(trimmed_name("a b.mp4"), "a b (trimmed).mp4");
    assert_eq!(
        trimmed_name("Screen Recording 2026-11-18 214500.mp4"),
        "Screen Recording 2026-11-18 214500 (trimmed).mp4"
    );
}

/// 1080p (`1920x1080`) DXVA decoders pad surfaces to `1920x1088`; verify both the GPU NV12
/// crop path (mid-GOP cut) and the lossless IDR stream-copy fast-path (keyframe-aligned cut)
/// produce frame-exact, A/V-synced clips.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn trim_1080p_padded_surface_is_exact_to_the_frame() {
    const FULL_HD: Size = Size { w: 1920, h: 1080 };
    let src = counter_clip_sized("trim-src-1080p", FULL_HD, 180);

    // Mid-GOP cut (exercises GPU NV12 CopySubresourceRegion crop on 1920x1088 -> 1920x1080).
    let dst_crop = Scratch::new("trim-dst-1080p-crop");
    trim(
        &src.0,
        TrimRange {
            first: 37,
            last: 145,
        },
        &dst_crop.0,
        |_| true,
    )
    .unwrap();
    let r = inspect(&dst_crop.0).unwrap();
    assert_eq!(r.frames, 109, "{r:?}");
    assert_eq!(r.first_counter, Some(37), "{r:?}");
    assert_eq!(r.last_counter, Some(145), "{r:?}");
    assert_eq!(r.counter_gaps, 0, "{r:?}");
    assert_eq!(r.size, FULL_HD, "{r:?}");
    assert!(r.has_audio, "{r:?}");
    assert!(
        r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
        "{r:?}"
    );

    // Keyframe-aligned tail cut (exercises lossless IDR stream-copy fast-path).
    let dst_copy = Scratch::new("trim-dst-1080p-copy");
    trim(
        &src.0,
        TrimRange {
            first: 0,
            last: 119,
        },
        &dst_copy.0,
        |_| true,
    )
    .unwrap();
    let r = inspect(&dst_copy.0).unwrap();
    assert_eq!(r.frames, 120, "{r:?}");
    assert_eq!(r.first_counter, Some(0), "{r:?}");
    assert_eq!(r.last_counter, Some(119), "{r:?}");
    assert_eq!(r.counter_gaps, 0, "{r:?}");
    assert_eq!(r.size, FULL_HD, "{r:?}");
    assert!(r.has_audio, "{r:?}");
    assert!(
        r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
        "{r:?}"
    );
}

/// A cut off a key frame goes through the graphics card (decoder textures copied straight to
/// the encoder) and gives the same frames at the same times as the way through memory.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn graphics_card_trim_matches_the_memory_way() {
    let src = counter_clip("trim-src-gpu", FRAMES);
    let range = TrimRange {
        first: 137,
        last: 502,
    };
    let mut times = Vec::new();
    for (gpu, want) in [(true, TrimRoute::Gpu), (false, TrimRoute::Memory)] {
        let dst = Scratch::new(if gpu { "trim-dst-gpu" } else { "trim-dst-mem" });
        let started = Instant::now();
        let route = trim_by(&src.0, range, &dst.0, |_| true, gpu, false).unwrap();
        eprintln!("{route:?} took {:?}", started.elapsed());
        assert_eq!(route, want);
        let r = inspect(&dst.0).unwrap();
        assert_eq!(r.frames, 366, "{r:?}");
        assert_eq!(r.first_counter, Some(137), "{r:?}");
        assert_eq!(r.last_counter, Some(502), "{r:?}");
        assert_eq!(r.counter_gaps, 0, "{r:?}");
        assert_eq!(r.size, SIZE, "{r:?}");
        assert!(
            r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
            "{r:?}"
        );
        let coded: Vec<_> = coded_frames(&dst.0)
            .unwrap()
            .iter()
            .map(|f| f.time)
            .collect();
        times.push((coded, r.duration));
    }
    assert_eq!(times[0], times[1]);
}

/// A cut off a key frame is encoded again only up to the next key frame and copied from
/// there: every frame decodes at its own time with its sound, the copied key frames stay key
/// frames, and a seek into the copied part shows the right picture.
#[test]
#[ignore = "media: encodes; run with --ignored"]
fn smart_trim_copies_from_the_next_key_frame() {
    let src = counter_clip("trim-src-smart", FRAMES);
    // A head of 43 frames, and one of a single frame (the key frame right after the cut).
    for (first, last, keys) in [
        (137, 502, &[0, 43, 103, 163, 223, 283, 343][..]),
        (179, 250, &[0, 1, 61][..]),
    ] {
        let dst = Scratch::new("trim-dst-smart");
        let started = Instant::now();
        let route = trim_by(
            &src.0,
            TrimRange { first, last },
            &dst.0,
            |_| true,
            true,
            true,
        );
        eprintln!("{route:?} took {:?}", started.elapsed());
        assert_eq!(route.unwrap(), TrimRoute::Smart);
        let frames = last - first + 1;
        let r = inspect(&dst.0).unwrap();
        eprintln!("trimmed: {r:?}");
        assert_eq!(r.frames, frames, "{r:?}");
        assert_eq!(r.first_counter, Some(first), "{r:?}");
        assert_eq!(r.last_counter, Some(last), "{r:?}");
        assert_eq!(r.counter_gaps, 0, "{r:?}");
        assert_eq!(r.repeated, 0, "{r:?}");
        assert_eq!(r.size, SIZE, "{r:?}");
        assert!(!r.fragmented, "{r:?}");
        assert!(r.has_audio, "{r:?}");
        assert!(
            r.worst_av_offset_ms.is_some_and(|o| o.abs() <= 40.0),
            "{r:?}"
        );
        let coded = coded_frames(&dst.0).unwrap();
        assert_eq!(coded.len() as u64, frames);
        for (i, f) in coded.iter().enumerate() {
            assert_eq!(nearest_frame(f.time, FPS), i as u64, "{f:?}");
        }
        // The head's own key frame, then the source's (180, 240, ...) from the cut.
        let found: Vec<usize> = (0..coded.len()).filter(|&i| coded[i].idr()).collect();
        assert_eq!(found, keys);
        // Into the head, onto the joint, and into the copied part.
        for n in [0, keys[1] as u64, frames - 10] {
            let at = time_of(n, FPS) + 10;
            assert_eq!(counter_at(&dst.0, at).unwrap(), Some(first + n), "{n}");
        }
    }
}
