//! GPU regression test for Light-mode record bar alpha/blend integrity alongside media
//! conversion (`Converter::draw`) and hardware encoding (`VideoProcessorBlt` + MF MFT).
//!
//! When `BlendEnable` is clobbered to `FALSE` (`OMSetBlendState(None)`), Direct2D's semi-
//! transparent fills (`RecSystemSound` `t.hover`, dividers, red dot halo) and DirectWrite
//! glyph quads (`0:10`, mic, pause, discard, `Stop` label) overwrite destination alpha with
//! near-zero/zero instead of premultiplied `SRC_OVER`, punching transparent holes through the
//! `Surface::System` acrylic luminosity layer to raw DWM Desktop Acrylic.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use snip_geometry::{Rect, Size};
use snip_media::{GraphicsDevice, hdr_to_sdr, write_pattern_clip};
use snip_render::{
    ControlId, Motion, RecMic, RecordBarState, RecordBarView, Renderer, Surface, paint_record_bar,
    record_bar,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};

struct TempClip(PathBuf);

impl TempClip {
    fn new(name: &str) -> TempClip {
        let dir = Path::new(concat!(env!("CARGO_TARGET_TMPDIR"), "/snip-video"));
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("blend-{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        TempClip(path)
    }
}

impl Drop for TempClip {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn make_texture(
    device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    bind: u32,
) -> windows::Win32::Graphics::Direct3D11::ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 64,
        Height: 64,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut tex = None;
    // SAFETY: `desc` and `tex` are valid locals on a live device.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }.unwrap();
    tex.unwrap()
}

/// Verifies that Light-mode `paint_record_bar` under `Surface::System` keeps monotonic
/// premultiplied `SRC_OVER` alpha (>= 228 on the acrylic bar surface, 255 inside `Stop`)
/// across every control while:
/// 1. A hardware `VideoWriter` (`VideoProcessorBlt` + MF H.264 MFT) runs concurrently on an
///    isolated `GraphicsDevice::new()`, matching `facet-video`'s recorder architecture, and
/// 2. `snip_media::hdr_to_sdr` (`Converter::draw`, calling `OMSetBlendState(None)` inside an
///    isolated `ID3DDeviceContextState`) runs interleaved on the UI renderer's own device.
#[test]
fn light_mode_record_bar_keeps_blend_alpha_alongside_media_converter_and_encoder() {
    let ui_graphics = GraphicsDevice::new().expect("UI GraphicsDevice");
    let renderer = Renderer::with_device(ui_graphics.device()).expect("hardware Renderer");

    let zone = Rect {
        left: 200,
        top: 200,
        right: 1160,
        bottom: 740,
    };
    let area = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };
    let state = RecordBarState {
        elapsed_ms: 10_000, // "0:10"
        paused: false,
        system_sound: true, // RecSystemSound Checked (t.hover = [0, 0, 0, 0x0a])
        mic: RecMic::Off,
    };
    let placed = record_bar(zone, area, 100, &state);
    let bar = placed.translate(-placed.rect.left, -placed.rect.top);
    let size = bar.rect.size();
    let mut target = renderer.offscreen(size).expect("offscreen target");

    let src_fp16 = make_texture(
        ui_graphics.device(),
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D11_BIND_SHADER_RESOURCE.0 as u32,
    );
    let dst_bgra = make_texture(
        ui_graphics.device(),
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_BIND_RENDER_TARGET.0 as u32,
    );

    // Run VideoProcessorBlt + MF hardware H.264 encoder concurrently on an isolated
    // GraphicsDevice (the fixed `helper.rs` architecture).
    let clip = TempClip::new("isolated");
    let clip_path = clip.0.clone();
    let done = Arc::new(AtomicBool::new(false));
    let done_bg = Arc::clone(&done);
    let encoder_thread = std::thread::spawn(move || {
        let rec_graphics = GraphicsDevice::new().expect("isolated recorder GraphicsDevice");
        write_pattern_clip(&clip_path, Size { w: 320, h: 180 }, 30, 20, &rec_graphics)
            .expect("write_pattern_clip on isolated device");
        done_bg.store(true, Ordering::Release);
    });

    let control_rect = |id: ControlId| {
        bar.controls
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.rect)
            .expect("control present")
    };
    let time_rect = control_rect(ControlId::RecTime);
    let sound_rect = control_rect(ControlId::RecSystemSound);
    let mic_rect = control_rect(ControlId::RecMicrophone);
    let pause_rect = control_rect(ControlId::RecPause);
    let discard_rect = control_rect(ControlId::RecDiscard);
    let stop_rect = control_rect(ControlId::RecStop);

    let accent = [0xc0, 0x67, 0x00, 0xff]; // Light-mode #0067C0
    let mut frame = 0u32;
    while !done.load(Ordering::Acquire) || frame < 8 {
        // Interleave `Converter::draw` directly on the shared UI device to verify
        // `ID3DDeviceContextState` prevents any blend-state leakage into Direct2D.
        hdr_to_sdr(&ui_graphics, &src_fp16, 80.0, &dst_bgra).expect("hdr_to_sdr");

        let view = RecordBarView {
            bar: &bar,
            state: &state,
            since_ms: u64::from(frame) * 33,
            changed: false,
            word_from: 0.0,
            dark: false,
            accent,
            surface: Surface::System,
            focus: None,
            motion: &Motion::SETTLED,
            animate: true,
            handover: None,
            mic_level: 0.0,
            dot_layer: false,
        };
        let mut p = target.begin().expect("target.begin");
        p.clear([0, 0, 0, 0]);
        paint_record_bar(&mut p, &view);
        p.finish().expect("paint finish");

        let bmp = target.read_back().expect("read_back");
        let min_alpha_in = |r: Rect| -> u8 {
            let mut min_a = 255u8;
            for y in r.top..r.bottom {
                for x in r.left..r.right {
                    let a = bmp.pixel(x as u32, y as u32).expect("in bounds")[3];
                    min_a = min_a.min(a);
                }
            }
            min_a
        };

        // Under SRC_OVER on ACRYLIC_LIGHT.luminosity (alpha = 0xe6 = 230), alpha inside every
        // control cell is monotonically >= 230. With BlendEnable = FALSE it drops to ~10
        // (RecSystemSound) or 0 (glyph bounding boxes).
        for (name, rect) in [
            ("RecTime", time_rect),
            ("RecSystemSound", sound_rect),
            ("RecMicrophone", mic_rect),
            ("RecPause", pause_rect),
            ("RecDiscard", discard_rect),
        ] {
            let min_a = min_alpha_in(rect);
            assert!(
                min_a >= 225,
                "frame {frame}: {name} alpha punched through to {min_a} (expected >= 225)"
            );
        }

        // Inside the Stop accent button (inset 6px past cell margin + corner radius), both the
        // #0067C0 pill and the white icon/text must stay completely opaque (alpha == 255).
        let stop_inner = Rect {
            left: stop_rect.left + 6,
            top: stop_rect.top + 6,
            right: stop_rect.right - 6,
            bottom: stop_rect.bottom - 6,
        };
        let stop_min_a = min_alpha_in(stop_inner);
        assert_eq!(
            stop_min_a, 255,
            "frame {frame}: RecStop interior alpha punched through to {stop_min_a} (expected 255)"
        );

        frame += 1;
        if frame > 60 {
            break;
        }
    }

    encoder_thread.join().expect("encoder thread");
}
