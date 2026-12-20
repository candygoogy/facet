//! GIF export on clips made with `VideoWriter` on the graphics card (a scrolling colour
//! gradient, more than 256 colours a frame) and remuxed as a recording is. No screen.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_media::*;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const FPS: u8 = 60;
const FULL_HD: Size = Size { w: 1920, h: 1080 };
const DIR: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video");

/// A file in the scratch folder, deleted (with any temporaries beside it) when dropped.
struct Scratch(PathBuf);

impl Scratch {
    /// `gif-<stem>-<pid>.<ext>`.
    fn new(stem: &str, ext: &str) -> Scratch {
        std::fs::create_dir_all(DIR).unwrap();
        let path = Path::new(DIR).join(format!("gif-{stem}-{}.{ext}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Scratch(path)
    }

    /// Files beside this one whose name starts with `~<name>.` (temporaries).
    fn temporaries(&self) -> Vec<PathBuf> {
        let name = self.0.file_name().unwrap().to_string_lossy().into_owned();
        std::fs::read_dir(DIR)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .is_some_and(|f| f.to_string_lossy().starts_with(&format!("~{name}.")))
            })
            .collect()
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

/// What a test clip shows.
#[derive(Clone, Copy)]
enum Pattern {
    /// A smooth gradient: far more than 256 colours a frame, so the palette is NeuQuant's.
    Gradient,
    /// Flat stripes of `STRIPES`, `STRIPE` pixels wide: a palette reproduces them almost
    /// exactly, so what is left of a colour error is the video path's.
    Stripes,
}

/// Saturated colours, near-black and near-white (B, G, R): a studio / full range mix-up or
/// the wrong YUV matrix moves at least one of them by more than 8.
const STRIPES: [[u8; 3]; 6] = [
    [30, 30, 200],
    [40, 190, 40],
    [200, 40, 30],
    [20, 20, 20],
    [230, 230, 230],
    [40, 200, 220],
];
const STRIPE: u32 = 256;

/// The picture's colour (B, G, R) at `x, y` (of the scrolling picture, twice the frame's width).
fn pattern_colour(pattern: Pattern, x: u32, y: u32, size: Size) -> [u8; 3] {
    match pattern {
        Pattern::Gradient => colour(x, y, size),
        Pattern::Stripes => STRIPES[(x / STRIPE) as usize % STRIPES.len()],
    }
}

/// The gradient's colour (B, G, R) at `x, y` of a `size` frame: red across, green down, a
/// blue 64-pixel checkerboard.
fn colour(x: u32, y: u32, size: Size) -> [u8; 3] {
    let r = (x % size.w) * 255 / size.w;
    let g = y * 255 / size.h;
    let b = if (x / 64 + y / 64).is_multiple_of(2) {
        64
    } else {
        192
    };
    [b as u8, g as u8, r as u8]
}

fn texture(device: &GraphicsDevice, size: Size, bgra: Option<&[u8]>) -> ID3D11Texture2D {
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
    let data = bgra.map(|b| D3D11_SUBRESOURCE_DATA {
        pSysMem: b.as_ptr().cast(),
        SysMemPitch: size.w * 4,
        SysMemSlicePitch: 0,
    });
    let mut t = None;
    // SAFETY: `desc` and `data` describe `bgra`, which outlives the call; the out pointer is
    // valid.
    unsafe {
        device
            .device()
            .CreateTexture2D(&desc, data.as_ref().map(std::ptr::from_ref), Some(&mut t))
    }
    .unwrap();
    t.unwrap()
}

/// A `size` clip of `seconds` at 60 fps whose picture scrolls left 8 pixels a frame, written
/// as fast as the encoder takes it, then remuxed to a plain MP4 like a finished recording.
fn make_clip(name: &str, size: Size, seconds: u32, pattern: Pattern) -> Scratch {
    make_clip_every(name, size, seconds, pattern, 1)
}

/// Only every `step`th picture is available. The final hold must survive
/// remux and GIF export even if there is no fresh picture at Stop.
fn make_clip_every(name: &str, size: Size, seconds: u32, pattern: Pattern, step: u64) -> Scratch {
    let clip = Scratch::new(name, "mp4");
    let device = GraphicsDevice::new().unwrap();
    let wide = Size {
        w: size.w * 2,
        h: size.h,
    };
    let mut bgra = Vec::with_capacity((wide.w * wide.h * 4) as usize);
    for y in 0..wide.h {
        for x in 0..wide.w {
            bgra.extend(pattern_colour(pattern, x, y, size));
            bgra.push(255);
        }
    }
    let wide = texture(&device, wide, Some(&bgra));
    let frames: Vec<_> = (0..3).map(|_| texture(&device, size, None)).collect();
    // SAFETY: plain getter on a live device.
    let ctx = unsafe { device.device().GetImmediateContext() }.unwrap();
    let mut writer = VideoWriter::create(&clip.0, size, FPS, &device).unwrap();
    let silence = vec![0.0f32; (AUDIO_RATE / u32::from(FPS) * AUDIO_CHANNELS) as usize];
    let count = u64::from(seconds) * u64::from(FPS);
    for n in 0..count {
        let t = time_of(n, FPS);
        if !n.is_multiple_of(step) {
            writer.write_audio(&silence, t).unwrap();
            continue;
        }
        let tex = &frames[(n % 3) as usize];
        let off = (n as u32 * 8) % size.w;
        let part = D3D11_BOX {
            left: off,
            top: 0,
            front: 0,
            right: off + size.w,
            bottom: size.h,
            back: 1,
        };
        // SAFETY: both textures are live BGRA textures; the box lies inside `wide`.
        unsafe { ctx.CopySubresourceRegion(tex, 0, 0, 0, 0, &wide, 0, Some(&part)) };
        let frame = SourceFrame {
            texture: tex.clone(),
            capture_time: t,
            content_size: size,
        };
        let since = Instant::now();
        loop {
            let before = writer.dropped_busy();
            writer.write_frame(&frame, t).unwrap();
            if writer.dropped_busy() == before {
                break;
            }
            assert!(since.elapsed() < Duration::from_secs(5), "encoder stuck");
            std::thread::sleep(Duration::from_millis(1));
        }
        // The writer interleaves the tracks: without sound it holds the video back.
        writer.write_audio(&silence, t).unwrap();
    }
    writer.finish_counting_at(time_of(count, FPS)).0.unwrap();
    remux_to_plain(&clip.0, Duration::from_secs(120)).unwrap();
    clip
}

/// What a GIF file holds.
struct Gif {
    size: Size,
    delays: Vec<u16>,
    repeat: gif::Repeat,
    /// The first frame as RGBA.
    first: Vec<u8>,
    /// Frames whose picture differs from the frame before (the first counts).
    changes: usize,
}

fn read_gif(path: &Path) -> Gif {
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let mut d = opts
        .read_info(std::io::BufReader::new(std::fs::File::open(path).unwrap()))
        .unwrap();
    let size = Size {
        w: u32::from(d.width()),
        h: u32::from(d.height()),
    };
    let (mut delays, mut first) = (Vec::new(), Vec::new());
    let (mut before, mut changes) = (Vec::new(), 0);
    while let Some(f) = d.read_next_frame().unwrap() {
        assert_eq!((f.left, f.top), (0, 0));
        assert_eq!((u32::from(f.width), u32::from(f.height)), (size.w, size.h));
        if delays.is_empty() {
            first = f.buffer.to_vec();
        }
        if *f.buffer != *before {
            changes += 1;
            before = f.buffer.to_vec();
        }
        delays.push(f.delay);
    }
    Gif {
        size,
        delays,
        repeat: d.repeat(),
        first,
        changes,
    }
}

fn opts(quality: GifQuality, width: u32) -> GifOptions {
    GifOptions {
        quality,
        width,
        max_seconds: GIF_MAX_SECONDS,
    }
}

fn export(clip: &Scratch, range: Option<TrimRange>, o: GifOptions) -> (Scratch, Gif) {
    let out = Scratch::new(&clip.0.file_stem().unwrap().to_string_lossy(), "gif");
    export_gif(&clip.0, range, o, &out.0, |_| true).unwrap();
    assert!(out.temporaries().is_empty(), "{:?}", out.temporaries());
    let g = read_gif(&out.0);
    (out, g)
}

fn total(delays: &[u16]) -> u32 {
    delays.iter().map(|&d| u32::from(d)).sum()
}

#[test]
#[ignore = "media: decodes and encodes"]
fn ten_seconds_high_at_640() {
    let clip = make_clip("high", FULL_HD, 10, Pattern::Stripes);
    let (_out, g) = export(&clip, None, opts(GifQuality::High, 640));
    assert_eq!(g.delays.len(), 240);
    assert_eq!(g.size, Size { w: 640, h: 360 });
    assert!(g.delays.iter().all(|&d| d == 4 || d == 5), "{:?}", g.delays);
    assert!(total(&g.delays).abs_diff(1000) <= 1, "{}", total(&g.delays));
    assert_eq!(g.repeat, gif::Repeat::Infinite);
    assert_stripes(&g, 0);
}

/// The first GIF frame (640 wide, from 1920) shows the stripes scrolled by `offset` source
/// pixels: each stripe's middle within 8 of its colour.
fn assert_stripes(g: &Gif, offset: u32) {
    let mut checked = 0;
    for i in 0..16 {
        let middle = STRIPE / 2 + STRIPE * i;
        let Some(x) = middle.checked_sub(offset).filter(|&x| x < 1920) else {
            continue;
        };
        let gx = x / 3;
        let p = &g.first[((180 * 640 + gx) * 4) as usize..][..3];
        let [b, gr, r] = pattern_colour(Pattern::Stripes, gx * 3 + offset, 540, FULL_HD);
        for (got, want) in p.iter().zip([r, gr, b]) {
            assert!(
                got.abs_diff(want) <= 8,
                "stripe {i} at GIF x {gx}: {p:?} vs {:?}",
                [r, gr, b]
            );
        }
        checked += 1;
    }
    assert!(checked >= 6, "{checked}");
}

#[test]
#[ignore = "media: decodes and encodes"]
fn ten_seconds_low() {
    let clip = make_clip("low", FULL_HD, 10, Pattern::Gradient);
    let (_out, g) = export(&clip, None, opts(GifQuality::Low, 640));
    assert_eq!(g.delays.len(), 120);
    assert!(g.delays.iter().all(|&d| d == 8 || d == 9), "{:?}", g.delays);
    assert!(total(&g.delays).abs_diff(1000) <= 1, "{}", total(&g.delays));
}

#[test]
#[ignore = "media: decodes and encodes"]
fn long_clip_stops_at_thirty_seconds() {
    let clip = make_clip("long", FULL_HD, 40, Pattern::Gradient);
    let (_out, g) = export(&clip, None, opts(GifQuality::High, 480));
    assert_eq!(g.delays.len(), 720);
    assert!(total(&g.delays).abs_diff(3000) <= 1, "{}", total(&g.delays));
}

#[test]
#[ignore = "media: decodes and encodes"]
fn small_clip_is_not_enlarged() {
    let clip = make_clip("small", Size { w: 300, h: 200 }, 2, Pattern::Gradient);
    let (_out, g) = export(&clip, None, opts(GifQuality::High, 640));
    assert_eq!(g.size, Size { w: 300, h: 200 });
    assert_eq!(g.delays.len(), 48);
}

#[test]
#[ignore = "media: decodes and encodes"]
fn range_limits_the_frames() {
    let clip = make_clip("range", FULL_HD, 10, Pattern::Stripes);
    let range = TrimRange {
        first: 60,
        last: 179,
    };
    let (_out, g) = export(&clip, Some(range), opts(GifQuality::High, 640));
    assert_eq!(g.delays.len(), 48);
    assert!(total(&g.delays).abs_diff(200) <= 1, "{}", total(&g.delays));
    // Frame 60 scrolled the picture 480 pixels: the first GIF frame starts there.
    assert_stripes(&g, 480);
}

#[test]
#[ignore = "media: decodes and encodes"]
fn left_out_frames_repeat_the_picture() {
    // Six pictures a second. Even the last must show for four GIF frames at 24.
    let clip = make_clip_every("still", FULL_HD, 10, Pattern::Stripes, 10);
    let (_out, g) = export(&clip, None, opts(GifQuality::High, 640));
    assert_eq!(g.delays.len(), 240);
    assert!(total(&g.delays).abs_diff(1000) <= 1, "{}", total(&g.delays));
    assert!((55..=61).contains(&g.changes), "{}", g.changes);
    assert_stripes(&g, 0);
}

#[test]
#[ignore = "media: decodes and encodes"]
fn estimate_is_near_the_result() {
    let clip = make_clip("estimate", FULL_HD, 10, Pattern::Gradient);
    let o = opts(GifQuality::High, 640);
    let estimate = estimate_gif_bytes(&clip.0, None, o, || false).unwrap();
    let (out, _g) = export(&clip, None, o);
    let real = std::fs::metadata(&out.0).unwrap().len();
    eprintln!("estimate {estimate} bytes, real {real} bytes");
    assert!(
        estimate.abs_diff(real) * 10 <= real * 3,
        "estimate {estimate} vs {real}"
    );
    // Both qualities from one decoding: High's is the same estimate, Low's near Low's GIF.
    let sizes = estimate_gif_sizes(&clip.0, None, 640, GIF_MAX_SECONDS, || false).unwrap();
    let cancelled = estimate_gif_sizes(&clip.0, None, 640, GIF_MAX_SECONDS, || true);
    assert!(
        matches!(cancelled, Err(MediaError::Cancelled)),
        "{cancelled:?}"
    );
    assert_eq!(sizes.high, estimate);
    let (low, _g) = export(&clip, None, opts(GifQuality::Low, 640));
    let real = std::fs::metadata(&low.0).unwrap().len();
    eprintln!("Low: estimate {} bytes, real {real} bytes", sizes.low);
    assert!(
        sizes.low.abs_diff(real) * 10 <= real * 3,
        "Low estimate {} vs {real}",
        sizes.low
    );
}

/// The estimate takes key frames, not every frame: on a clip with frames left out (key
/// frames far apart) it stays near the GIF made, and a second one, on the device kept from
/// the first, is the same.
#[test]
#[ignore = "media: decodes and encodes"]
fn estimate_of_a_clip_with_left_out_frames_is_near_the_result() {
    let clip = make_clip_every("estimate-still", FULL_HD, 10, Pattern::Stripes, 10);
    let range = None;
    let o = opts(GifQuality::High, 640);
    let estimate = estimate_gif_bytes(&clip.0, range, o, || false).unwrap();
    let again = estimate_gif_bytes(&clip.0, range, o, || false).unwrap();
    release_gif_device();
    assert_eq!(again, estimate);
    let (out, g) = export(&clip, range, o);
    assert_eq!(g.delays.len(), 240);
    let real = std::fs::metadata(&out.0).unwrap().len();
    eprintln!("estimate {estimate} bytes, real {real} bytes");
    assert!(
        estimate.abs_diff(real) * 10 <= real,
        "estimate {estimate} vs {real}"
    );
}

#[test]
#[ignore = "media: decodes and encodes"]
fn cancel_leaves_no_file() {
    let clip = make_clip("cancel", FULL_HD, 10, Pattern::Gradient);
    let out = Scratch::new("cancel", "gif");
    let r = export_gif(&clip.0, None, opts(GifQuality::High, 640), &out.0, |p| {
        p < 0.5
    });
    assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
    assert!(!out.0.exists());
    assert!(out.temporaries().is_empty(), "{:?}", out.temporaries());
    let r = estimate_gif_bytes(&clip.0, None, opts(GifQuality::High, 640), || true);
    assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
}

/// Provisional unless run from an ordinary terminal (a lower-priority process on fewer
/// cores gives slower numbers).
#[test]
#[ignore = "media: decodes and encodes, takes long"]
fn thirty_seconds_high_at_640_exports_in_under_20_seconds() {
    let clip = make_clip("timing", Size { w: 3840, h: 2160 }, 30, Pattern::Gradient);
    let out = Scratch::new("timing", "gif");
    let start = Instant::now();
    export_gif(&clip.0, None, opts(GifQuality::High, 640), &out.0, |_| true).unwrap();
    let took = start.elapsed();
    let bytes = std::fs::metadata(&out.0).unwrap().len();
    eprintln!("30 s 4K60 -> GIF High 640: {took:?}, {bytes} bytes");
    assert_eq!(read_gif(&out.0).delays.len(), 720);
    assert!(took < Duration::from_secs(20), "{took:?}");
}

#[test]
#[ignore = "media: needs the GPU's video engine"]
fn strip_thumbnails_decodes_opaque_frames_and_respects_cancel() {
    let clip = make_clip("strip", Size { w: 640, h: 360 }, 2, Pattern::Stripes);
    let thumbs = strip_thumbnails(
        &clip.0,
        media_device().unwrap().device(),
        &[0, 30, 60, 90],
        48,
        &|| false,
    )
    .unwrap();
    assert_eq!(thumbs.len(), 4);
    for bmp in &thumbs {
        assert_eq!(bmp.size.h, 48);
        assert!(bmp.size.w > 0);
        assert_eq!(bmp.bgra.len(), (bmp.size.w * bmp.size.h * 4) as usize);
        assert!(bmp.bgra.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
    }
    let cancelled = strip_thumbnails(
        &clip.0,
        media_device().unwrap().device(),
        &[0, 30, 60, 90],
        48,
        &|| true,
    );
    assert!(matches!(cancelled, Err(MediaError::Cancelled)));
}
