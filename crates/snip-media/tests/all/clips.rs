//! Clips made for the tests: files in the scratch folder, the test pattern's frames as
//! textures, and its tone.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snip_geometry::Size;
use snip_media::marks::{TONE_HZ, TONE_MS, draw_marks};
use snip_media::{GraphicsDevice, SourceFrame, VideoWriter, time_of};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

const FPS: usize = 60;

pub(super) fn write_paced(
    writer: &mut VideoWriter,
    start: Instant,
    frames: u64,
    size: Size,
    picture: impl Fn(u64) -> ID3D11Texture2D,
    sound: impl Fn(u64) -> Vec<f32>,
) {
    for n in 0..frames {
        let t = time_of(n, FPS as u8);
        let due = start + Duration::from_nanos(t as u64 * 100);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        let frame = SourceFrame {
            texture: picture(n),
            capture_time: t,
            content_size: size,
        };
        writer.write_frame(&frame, t).unwrap();
        writer.write_audio(&sound(n), t).unwrap();
    }
}

const RATE: usize = 48_000;

/// A file in the scratch folder, deleted (with any temporaries beside it) when dropped.
pub struct Clip(pub PathBuf);

impl Clip {
    /// `<name>-<pid>.mp4`.
    pub fn new(name: &str) -> Clip {
        Clip::with_extension(name, "mp4")
    }

    /// The same clip beyond MAX_PATH, with room in the filename for the PID and extension.
    pub fn long_copy(&self, name: &str) -> Clip {
        let copy = Clip::new(&format!("{name:_<240}"));
        std::fs::copy(&self.0, &copy.0).unwrap();
        copy
    }

    pub fn with_extension(name: &str, extension: &str) -> Clip {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video"));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{name}-{}.{extension}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Clip(path)
    }

    /// Files a job left beside this one (`~<name>.<pid>-<n>.facet-tmp`).
    pub fn temporaries(&self) -> Vec<PathBuf> {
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
    pub fn assert_absent(&self) {
        assert!(!self.0.exists(), "{} exists", self.0.display());
        assert!(self.temporaries().is_empty(), "{:?}", self.temporaries());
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

/// A BGRA texture of `size`, holding `bgra` (rows without padding) if given.
pub fn texture(device: &GraphicsDevice, size: Size, bgra: Option<&[u8]>) -> ID3D11Texture2D {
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

/// The pattern's frame `n` on the graphics card: grey with the marks, stripe on each second's
/// first frame.
pub fn pattern_texture(device: &GraphicsDevice, size: Size, n: u64) -> ID3D11Texture2D {
    let stride = size.w as usize * 4;
    let mut bgra = vec![128u8; stride * size.h as usize];
    draw_marks(&mut bgra, stride, size, n, n.is_multiple_of(FPS as u64));
    texture(device, size, Some(&bgra))
}

/// Frame `n`'s share of the sound: the 1 kHz tone during each second's first `TONE_MS`.
pub fn sound_for(n: u64) -> Vec<f32> {
    let per_frame = RATE / FPS;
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
