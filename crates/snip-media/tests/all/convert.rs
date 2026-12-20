//! HDR to normal colours on the graphics card, checked against the CPU oracle
//! `snip_capture::scrgb_to_srgb8`. Offscreen: no window, no screen.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use snip_capture::scrgb_to_srgb8;
use snip_media::{GraphicsDevice, hdr_to_sdr};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};

const W: u32 = 128;

/// IEEE half float bits to `f32`.
fn half(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = i32::from((h >> 10) & 0x1f);
    let m = f32::from(h & 0x3ff);
    sign * match e {
        0 => m * 2f32.powi(-24),
        0x1f if m == 0.0 => f32::INFINITY,
        0x1f => f32::NAN,
        e => (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

/// Every 37th non-negative half up to infinity, a few negatives and a NaN.
fn values() -> Vec<u16> {
    let mut v: Vec<u16> = (0..=0x7c00u16).step_by(37).collect();
    v.extend([0x7c00, 0x7e00, 0xbc00, 0x8001, 0x3c00, 0x4100, 0x4600]);
    v
}

fn texture(
    g: &GraphicsDevice,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
    bind: u32,
    data: Option<&[u8]>,
    pitch: u32,
) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: if bind == 0 {
            D3D11_USAGE_STAGING
        } else {
            D3D11_USAGE_DEFAULT
        },
        BindFlags: bind,
        CPUAccessFlags: if bind == 0 {
            D3D11_CPU_ACCESS_READ.0 as u32
        } else {
            0
        },
        MiscFlags: 0,
    };
    let init = data.map(|d| D3D11_SUBRESOURCE_DATA {
        pSysMem: d.as_ptr().cast(),
        SysMemPitch: pitch,
        SysMemSlicePitch: 0,
    });
    let mut t = None;
    // SAFETY: the description and the initial data (when given) are valid for the call.
    unsafe {
        g.device()
            .CreateTexture2D(&desc, init.as_ref().map(std::ptr::from_ref), Some(&mut t))
    }
    .unwrap();
    t.unwrap()
}

fn read_back(g: &GraphicsDevice, src: &ID3D11Texture2D, w: u32, h: u32) -> Vec<u8> {
    let staging = texture(g, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 0, None, 0);
    // SAFETY: both textures are live, same size and format; the map is undone below.
    unsafe {
        let ctx = g.device().GetImmediateContext().unwrap();
        ctx.CopyResource(&staging, src);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
            .unwrap();
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            let row = std::slice::from_raw_parts(
                m.pData.cast::<u8>().add(y * m.RowPitch as usize),
                w as usize * 4,
            );
            out.extend_from_slice(row);
        }
        ctx.Unmap(&staging, 0);
        out
    }
}

#[test]
fn hdr_to_sdr_matches_the_cpu_oracle() {
    let g = GraphicsDevice::new().unwrap();
    let v = values();
    let n = v.len();
    let h = n.div_ceil(W as usize) as u32;
    // Pixel i: r = v[i], g = v[i + 7], b = v[i + 13], a cycling through 1, 0.5, 0, 1.
    let alphas = [0x3c00u16, 0x3800, 0x0000, 0x3c00];
    let mut px: Vec<[u16; 4]> = (0..(W * h) as usize)
        .map(|i| {
            [
                v[i % n],
                v[(i + 7) % n],
                v[(i + 13) % n],
                alphas[i % alphas.len()],
            ]
        })
        .collect();
    px.truncate((W * h) as usize);
    let bytes: Vec<u8> = px
        .iter()
        .flat_map(|p| p.iter().flat_map(|c| c.to_le_bytes()))
        .collect();
    let src = texture(
        &g,
        W,
        h,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
        D3D11_BIND_SHADER_RESOURCE.0 as u32,
        Some(&bytes),
        W * 8,
    );
    let dst = texture(
        &g,
        W,
        h,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        None,
        0,
    );
    for white in [80.0f32, 200.0, 480.0] {
        hdr_to_sdr(&g, &src, white, &dst).unwrap();
        let got = read_back(&g, &dst, W, h);
        for (i, p) in px.iter().enumerate() {
            let want = scrgb_to_srgb8([half(p[0]), half(p[1]), half(p[2]), half(p[3])], white);
            let want_bgra = [want[2], want[1], want[0], want[3]];
            let have = &got[i * 4..i * 4 + 4];
            for c in 0..4 {
                let d = (i32::from(have[c]) - i32::from(want_bgra[c])).abs();
                assert!(
                    d <= 1,
                    "white {white}, pixel {i} {p:04x?}: got {have:?}, want {want_bgra:?}"
                );
            }
        }
    }
}
