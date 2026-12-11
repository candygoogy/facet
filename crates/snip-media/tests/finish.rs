//! The recording finished in place at Stop (V1) against the Media Foundation copy, on clips
//! made from the test pattern on the graphics card. No screen: the frames are generated.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_media::*;

const SIZE: Size = Size { w: 960, h: 540 };
const FPS: u8 = 60;
/// Three seconds: three key frames, ten fragments.
const FRAMES: u64 = 180;

/// A clip path in the scratch folder, deleted (with any remux temporaries) when dropped.
struct Clip(PathBuf);

impl Clip {
    fn new(name: &str) -> Clip {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-finish"));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Clip(path)
    }

    /// A copy of `self` named `name`.
    fn copy(&self, name: &str) -> Clip {
        let c = Clip::new(name);
        std::fs::copy(&self.0, &c.0).unwrap();
        c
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

/// A fragmented recording of the test pattern with a sound track, as the recorder leaves it.
fn fragmented(name: &str) -> Clip {
    let device = GraphicsDevice::new().unwrap();
    let clip = Clip::new(name);
    write_pattern_clip(&clip.0, SIZE, FPS, FRAMES, &device).unwrap();
    assert!(clip_is_fragmented(&clip.0).unwrap());
    clip
}

/// The file's top-level box types.
fn top_level(path: &Path) -> Vec<String> {
    let f = std::fs::File::open(path).unwrap();
    let len = f.metadata().unwrap().len();
    let mut out = Vec::new();
    let mut pos = 0u64;
    while pos < len {
        let mut h = [0u8; 16];
        f.seek_read(&mut h, pos).unwrap();
        let size = match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
            1 => u64::from_be_bytes(h[8..16].try_into().unwrap()),
            s => u64::from(s),
        };
        out.push(String::from_utf8_lossy(&h[4..8]).into_owned());
        assert!(size >= 8, "box at {pos}");
        pos += size;
    }
    assert_eq!(pos, len);
    out
}

fn bytes_at(path: &Path, offset: u64, size: u32) -> Vec<u8> {
    let f = std::fs::File::open(path).unwrap();
    let mut b = vec![0u8; size as usize];
    f.seek_read(&mut b, offset).unwrap();
    b
}

/// The two plain files hold the same samples: per track the same sizes, key frames, data
/// and timestamps (the copy rounds through 100 ns units: one unit of the timescale apart).
fn assert_same_index(copy: &Path, in_place: &Path) {
    let a = plain_tables(copy).unwrap();
    let b = plain_tables(in_place).unwrap();
    assert_eq!(a.len(), b.len(), "tracks");
    for (ta, tb) in a.iter().zip(&b) {
        assert_eq!(ta.handler, tb.handler);
        let name = String::from_utf8_lossy(&ta.handler).into_owned();
        assert_eq!(ta.samples.len(), tb.samples.len(), "{name} samples");
        let keys = |t: &TableTrack| -> Vec<usize> {
            (0..t.samples.len())
                .filter(|&i| t.samples[i].sync)
                .collect()
        };
        assert_eq!(keys(ta), keys(tb), "{name} key frames");
        let ticks = |t: &TableTrack, s: &TableSample| {
            (i128::from(s.decode_time) * 10_000_000 / i128::from(t.timescale)) as i64
        };
        let unit = 10_000_000 / i64::from(ta.timescale.min(tb.timescale)) + 1;
        for (i, (sa, sb)) in ta.samples.iter().zip(&tb.samples).enumerate() {
            assert_eq!(sa.size, sb.size, "{name} sample {i} size");
            assert_eq!(sa.cto, sb.cto, "{name} sample {i} composition offset");
            let (xa, xb) = (ticks(ta, sa), ticks(tb, sb));
            assert!(
                (xa - xb).abs() <= unit,
                "{name} sample {i}: {xa} against {xb}"
            );
            assert_eq!(
                bytes_at(copy, sa.offset, sa.size),
                bytes_at(in_place, sb.offset, sb.size),
                "{name} sample {i} data"
            );
        }
    }
}

/// A plain clip of `FRAMES` frames that decodes in full.
fn assert_plays(path: &Path) -> ClipReport {
    let r = inspect(path).unwrap();
    assert_eq!(
        (r.frames, r.counter_gaps, r.repeated),
        (FRAMES, 0, 0),
        "{r:?}"
    );
    assert_eq!(r.first_counter, Some(0), "{r:?}");
    assert!(r.has_audio, "{r:?}");
    r
}

#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn in_place_matches_the_copy() {
    let frag = fragmented("match");
    let copied = frag.copy("match-copy");
    let finished = frag.copy("match-in-place");
    remux_by_copy(&copied.0, Duration::from_secs(30)).unwrap();
    remux_to_plain(&finished.0, Duration::from_secs(30)).unwrap();
    // The fragmented index and every fragment are inside one `mdat`, as in the copy.
    assert_eq!(top_level(&finished.0), ["ftyp", "uuid", "mdat", "moov"]);
    assert!(
        std::fs::metadata(&finished.0).unwrap().len() > std::fs::metadata(&frag.0).unwrap().len()
    );
    assert!(!clip_is_fragmented(&finished.0).unwrap());
    assert_same_index(&copied.0, &finished.0);

    let (a, b) = (assert_plays(&copied.0), assert_plays(&finished.0));
    assert!(!a.fragmented && !b.fragmented);
    assert!(
        (a.duration - b.duration).abs() <= frame_duration(FPS),
        "{a:?} {b:?}"
    );
    let keys = |p: &Path| -> Vec<(Ticks, bool, bool)> {
        coded_frames(p)
            .unwrap()
            .iter()
            .map(|c| (c.time, c.key, c.idr()))
            .collect()
    };
    let (ka, kb) = (keys(&copied.0), keys(&finished.0));
    assert_eq!(ka.len(), kb.len());
    for (x, y) in ka.iter().zip(&kb) {
        assert!((x.0 - y.0).abs() <= 1, "{x:?} {y:?}");
        assert_eq!((x.1, x.2), (y.1, y.2), "{x:?} {y:?}");
    }
    // Seeks land on the exact frame, as in the copy.
    for n in [0u64, 1, 59, 60, 61, 119, 137, 179] {
        let t = time_of(n, FPS) + frame_duration(FPS) / 4;
        assert_eq!(counter_at(&finished.0, t).unwrap(), Some(n), "frame {n}");
    }
    // Trim's stream copy (a start on a key frame) takes it.
    let trimmed = Clip::new("match-trimmed");
    trim(
        &finished.0,
        TrimRange {
            first: 60,
            last: FRAMES - 1,
        },
        &trimmed.0,
        |_| true,
    )
    .unwrap();
    let t = inspect(&trimmed.0).unwrap();
    assert_eq!(
        (t.frames, t.first_counter),
        (FRAMES - 60, Some(60)),
        "{t:?}"
    );
}

/// Where the first top-level box of `kind` starts.
fn box_start(path: &Path, kind: &str) -> u64 {
    let f = std::fs::File::open(path).unwrap();
    let mut pos = 0u64;
    for k in top_level(path) {
        if k == kind {
            return pos;
        }
        let mut h = [0u8; 16];
        f.seek_read(&mut h, pos).unwrap();
        pos += match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
            1 => u64::from_be_bytes(h[8..16].try_into().unwrap()),
            s => u64::from(s),
        };
    }
    panic!("no {kind}");
}

/// The pass stopped after each step, as a crash there would leave the file: it still plays
/// in full, and a later pass finishes it as an uninterrupted one does. So does a commit write
/// torn in two (only its size field, or only its type, on the disk).
#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn a_crash_between_steps_leaves_a_clip_that_plays() {
    let frag = fragmented("crash");
    let whole = frag.copy("crash-whole");
    remux_to_plain(&whole.0, Duration::from_secs(30)).unwrap();
    for step in [FinishStep::Appended, FinishStep::Sized] {
        let c = frag.copy(&format!("crash-{step:?}"));
        finish_in_place_until(&c.0, step).unwrap();
        let r = assert_plays(&c.0);
        eprintln!("stopped after {step:?}: {:?} {r:?}", top_level(&c.0));
        remux_to_plain(&c.0, Duration::from_secs(30)).unwrap();
        assert_eq!(top_level(&c.0), top_level(&whole.0), "{step:?}");
        assert_eq!(
            std::fs::read(&c.0).unwrap(),
            std::fs::read(&whole.0).unwrap(),
            "{step:?}"
        );
    }
    let torn = |name: &str, at: u64, bytes: &[u8]| {
        let c = frag.copy(name);
        finish_in_place_until(&c.0, FinishStep::Sized).unwrap();
        let pdin = box_start(&c.0, "pdin");
        let f = std::fs::OpenOptions::new().write(true).open(&c.0).unwrap();
        f.seek_write(bytes, pdin + at).unwrap();
        drop(f);
        assert_plays(&c.0);
        c
    };
    // Only the size: a `pdin` spanning what the `mdat` would; a plain clip.
    let c = torn("crash-torn-size", 0, &1u32.to_be_bytes());
    assert_eq!(top_level(&c.0), ["ftyp", "uuid", "pdin", "moov"]);
    assert!(!clip_is_fragmented(&c.0).unwrap());
    // Only the type: a 20-byte `mdat` before the fragmented clip, which a later pass finishes.
    let c = torn("crash-torn-type", 4, b"mdat");
    remux_to_plain(&c.0, Duration::from_secs(30)).unwrap();
    assert_eq!(
        std::fs::read(&c.0).unwrap(),
        std::fs::read(&whole.0).unwrap()
    );
}

/// A file the pass does not know (here: a box it has never seen) is copied as before.
#[test]
#[ignore = "media: needs the GPU encoder; run with --ignored"]
fn a_file_the_pass_refuses_is_copied() {
    let frag = fragmented("refused");
    let mut odd = std::fs::read(&frag.0).unwrap();
    odd.extend_from_slice(&[0, 0, 0, 12, b'a', b'b', b'c', b'd', 1, 2, 3, 4]);
    std::fs::write(&frag.0, &odd).unwrap();
    remux_to_plain(&frag.0, Duration::from_secs(30)).unwrap();
    // Copied: smaller than the fragmented file (the pass would have added its index).
    assert_eq!(top_level(&frag.0), ["ftyp", "uuid", "mdat", "moov"]);
    assert!(std::fs::metadata(&frag.0).unwrap().len() < odd.len() as u64);
    let r = assert_plays(&frag.0);
    assert!(!r.fragmented, "{r:?}");
}

/// Provisional timing of the pass against the copy on a longer clip of noise (which the
/// encoder cannot squeeze): `SNIP_FINISH_SECONDS` (default 20) at 1920x1080, 60 fps.
#[test]
#[ignore = "timing: run by hand with --ignored --nocapture"]
fn in_place_against_the_copy_timing() {
    let seconds: u64 = std::env::var("SNIP_FINISH_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let size = Size { w: 1920, h: 1080 };
    let device = GraphicsDevice::new().unwrap();
    let frag = Clip::new("timing");
    let noise: Vec<_> = (0..8u32).map(|k| noise_texture(&device, size, k)).collect();
    let mut writer = VideoWriter::create(&frag.0, size, FPS, &device).unwrap();
    let silence = vec![0.0f32; AUDIO_RATE as usize / usize::from(FPS) * 2];
    let start = Instant::now();
    for n in 0..seconds * u64::from(FPS) {
        let t = time_of(n, FPS);
        // Twice real time: the encoder keeps up without dropping.
        let due = start + Duration::from_nanos(t as u64 * 50);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let frame = SourceFrame {
            texture: noise[(n % 8) as usize].clone(),
            capture_time: t,
            content_size: size,
        };
        writer.write_frame(&frame, t).unwrap();
        writer.write_audio(&silence, t).unwrap();
    }
    writer.finish().unwrap();
    let bytes = std::fs::metadata(&frag.0).unwrap().len();
    let copied = frag.copy("timing-copy");
    let finished = frag.copy("timing-in-place");
    let t0 = Instant::now();
    remux_by_copy(&copied.0, Duration::from_secs(600)).unwrap();
    let copy_ms = t0.elapsed().as_millis();
    let t0 = Instant::now();
    remux_to_plain(&finished.0, Duration::from_secs(600)).unwrap();
    let in_place_ms = t0.elapsed().as_millis();
    eprintln!(
        "{seconds} s, {} MB: copy {copy_ms} ms, in place {in_place_ms} ms (provisional)",
        bytes >> 20
    );
    assert_same_index(&copied.0, &finished.0);
}

/// A BGRA texture of pseudo-random noise.
fn noise_texture(
    device: &GraphicsDevice,
    size: Size,
    seed: u32,
) -> windows::Win32::Graphics::Direct3D11::ID3D11Texture2D {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
        D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    let mut x = 0x9e37_79b9u32 ^ seed.wrapping_mul(0x85eb_ca6b);
    let bgra: Vec<u8> = (0..size.w * size.h * 4)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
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
        SysMemPitch: size.w * 4,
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
