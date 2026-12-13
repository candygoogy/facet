//! GPU-side HDR (`DXGI_FORMAT_R16G16B16A16_FLOAT`) to SDR (`DXGI_FORMAT_B8G8R8A8_UNORM`)
//! tone-mapping on the caller's own Direct3D 11 device and immediate context.
//!
//! Converting 4K HDR captures on the CPU requires a 66.4 MB staging readback, a synchronous
//! GPU stall, a 33.2 MB buffer allocation, an 8.3M-pixel scalar loop, and a 33.2 MB upload.
//! One full-screen draw on the graphics card does the same in VRAM. The draw runs on the
//! caller's immediate context inside its own `ID3DDeviceContextState`
//! (`ID3D11DeviceContext1::SwapDeviceContextState`, Direct3D 11.1 device sharing), under the
//! device's `ID3D11Multithread` lock, so the caller's Direct2D / Direct3D state is put back
//! exactly as it was. It reads the captured frame through a shader view and writes straight
//! into the texture the shot keeps: no second device, no shared textures, no copies, and no
//! CPU wait unless the caller asks for one (as the SDR copy). It once ran on a second device
//! with a shared texture pair and two CPU waits; on a 4K source that cost ~150 ms and ~28 MB
//! private for the first conversion, ~8 ms after each idle trim (the pair rebuilt) and
//! ~0.7 ms warm, against ~3 ms, ~0.25 ms and ~0.2 ms now (2026-12-11, provisional).
//!
//! If any GPU step fails (no Direct3D 11.1 context state), callers fall back transparently to
//! [`crate::hdr::HalfToSrgb8`].
//!
//! ## HLSL source (compiled with Windows SDK `fxc.exe /nologo /Gis /O3`)
//!
//! ```hlsl
//! // vs_4_0 /E vs_main
//! float4 vs_main(uint id : SV_VertexID) : SV_Position {
//!     float2 uv = float2((id << 1) & 2, id & 2);
//!     return float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
//! }
//!
//! // ps_4_0 /E ps_main
//! Texture2D<float4> src_tex : register(t0);
//! cbuffer Params : register(b0) {
//!     float inv_white;
//!     float3 _pad;
//! };
//! float linear_to_srgb(float v) {
//!     if (!(v > 0.0)) return 0.0;
//!     if (v >= 1.0) return 1.0;
//!     return (v <= 0.0031308) ? (12.92 * v) : (1.055 * pow(max(v, 0.0), 1.0 / 2.4) - 0.055);
//! }
//! float4 ps_main(float4 pos : SV_Position) : SV_Target {
//!     float4 c = src_tex.Load(int3(pos.xy, 0));
//!     float3 lin = c.rgb * inv_white;
//!     float r = linear_to_srgb(lin.r);
//!     float g = linear_to_srgb(lin.g);
//!     float b = linear_to_srgb(lin.b);
//!     float a = (c.a > 0.0) ? min(c.a, 1.0) : 0.0;
//!     return float4(r, g, b, a);
//! }
//! ```

use std::sync::{Mutex, PoisonError};

use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BUFFER_DESC, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIEWPORT, ID3D11Buffer, ID3D11Device, ID3D11Device1, ID3D11DeviceContext1,
    ID3D11Multithread, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11ShaderResourceView,
    ID3D11Texture2D, ID3D11VertexShader, ID3DDeviceContextState,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::core::Interface;

use crate::freeze::{Gpu, Use};
use crate::hdr::white_scale;

const VS_DXBC: &[u8] = &[
    0x44, 0x58, 0x42, 0x43, 0x1A, 0xF8, 0xFF, 0x52, 0xFF, 0x40, 0x83, 0x83, 0xE3, 0x40, 0x4E, 0x5D,
    0xC5, 0xA9, 0x03, 0x4B, 0x01, 0x00, 0x00, 0x00, 0x78, 0x02, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00,
    0x34, 0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0xB4, 0x00, 0x00, 0x00, 0xE8, 0x00, 0x00, 0x00,
    0xFC, 0x01, 0x00, 0x00, 0x52, 0x44, 0x45, 0x46, 0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1C, 0x00, 0x00, 0x00, 0x00, 0x04, 0xFE, 0xFF,
    0x00, 0xA1, 0x00, 0x00, 0x1C, 0x00, 0x00, 0x00, 0x4D, 0x69, 0x63, 0x72, 0x6F, 0x73, 0x6F, 0x66,
    0x74, 0x20, 0x28, 0x52, 0x29, 0x20, 0x48, 0x4C, 0x53, 0x4C, 0x20, 0x53, 0x68, 0x61, 0x64, 0x65,
    0x72, 0x20, 0x43, 0x6F, 0x6D, 0x70, 0x69, 0x6C, 0x65, 0x72, 0x20, 0x31, 0x30, 0x2E, 0x31, 0x00,
    0x49, 0x53, 0x47, 0x4E, 0x2C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
    0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x53, 0x56, 0x5F, 0x56, 0x65, 0x72, 0x74, 0x65,
    0x78, 0x49, 0x44, 0x00, 0x4F, 0x53, 0x47, 0x4E, 0x2C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x08, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x53, 0x56, 0x5F, 0x50,
    0x6F, 0x73, 0x69, 0x74, 0x69, 0x6F, 0x6E, 0x00, 0x53, 0x48, 0x44, 0x52, 0x0C, 0x01, 0x00, 0x00,
    0x40, 0x00, 0x01, 0x00, 0x43, 0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x04, 0x12, 0x10, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x67, 0x00, 0x00, 0x04, 0xF2, 0x20, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x68, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x00,
    0x29, 0x00, 0x00, 0x07, 0x12, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0A, 0x10, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x07,
    0x12, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x40, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x07, 0x42, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x0A, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x56, 0x00, 0x00, 0x05, 0x32, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x86, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x0A, 0x32, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x0A, 0x32, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x80, 0xBF, 0x00, 0x00, 0x80, 0x3F,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00, 0x08, 0xC2, 0x20, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3F, 0x3E, 0x00, 0x00, 0x01, 0x53, 0x54, 0x41, 0x54,
    0x74, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

const PS_DXBC: &[u8] = &[
    0x44, 0x58, 0x42, 0x43, 0x60, 0xE7, 0xAE, 0x23, 0x88, 0xBE, 0x79, 0xC4, 0xC3, 0x1B, 0x57, 0xD3,
    0xEE, 0x63, 0x3D, 0x3F, 0x01, 0x00, 0x00, 0x00, 0x24, 0x05, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00,
    0x34, 0x00, 0x00, 0x00, 0x4C, 0x01, 0x00, 0x00, 0x80, 0x01, 0x00, 0x00, 0xB4, 0x01, 0x00, 0x00,
    0xA8, 0x04, 0x00, 0x00, 0x52, 0x44, 0x45, 0x46, 0x10, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x6C, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x1C, 0x00, 0x00, 0x00, 0x00, 0x04, 0xFF, 0xFF,
    0x00, 0xA1, 0x00, 0x00, 0xE8, 0x00, 0x00, 0x00, 0x5C, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x05, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x0D, 0x00, 0x00, 0x00, 0x64, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x73, 0x72, 0x63, 0x5F, 0x74, 0x65, 0x78, 0x00,
    0x50, 0x61, 0x72, 0x61, 0x6D, 0x73, 0x00, 0xAB, 0x64, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x84, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0xB4, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xD0, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
    0x0C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xD8, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x69, 0x6E, 0x76, 0x5F, 0x77, 0x68, 0x69, 0x74, 0x65, 0x00, 0xAB, 0xAB, 0x00, 0x00, 0x03, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x5F, 0x70, 0x61, 0x64,
    0x00, 0xAB, 0xAB, 0xAB, 0x01, 0x00, 0x03, 0x00, 0x01, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x4D, 0x69, 0x63, 0x72, 0x6F, 0x73, 0x6F, 0x66, 0x74, 0x20, 0x28, 0x52,
    0x29, 0x20, 0x48, 0x4C, 0x53, 0x4C, 0x20, 0x53, 0x68, 0x61, 0x64, 0x65, 0x72, 0x20, 0x43, 0x6F,
    0x6D, 0x70, 0x69, 0x6C, 0x65, 0x72, 0x20, 0x31, 0x30, 0x2E, 0x31, 0x00, 0x49, 0x53, 0x47, 0x4E,
    0x2C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0F, 0x03, 0x00, 0x00, 0x53, 0x56, 0x5F, 0x50, 0x6F, 0x73, 0x69, 0x74, 0x69, 0x6F, 0x6E, 0x00,
    0x4F, 0x53, 0x47, 0x4E, 0x2C, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
    0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00, 0x53, 0x56, 0x5F, 0x54, 0x61, 0x72, 0x67, 0x65,
    0x74, 0x00, 0xAB, 0xAB, 0x53, 0x48, 0x44, 0x52, 0xEC, 0x02, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00,
    0xBB, 0x00, 0x00, 0x00, 0x59, 0x00, 0x00, 0x04, 0x46, 0x8E, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x58, 0x18, 0x00, 0x04, 0x00, 0x70, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x55, 0x55, 0x00, 0x00, 0x64, 0x20, 0x00, 0x04, 0x32, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x65, 0x00, 0x00, 0x03, 0xF2, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x68, 0x00, 0x00, 0x02, 0x04, 0x00, 0x00, 0x00, 0x1B, 0x00, 0x00, 0x05, 0x32, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00, 0x08,
    0xC2, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2D, 0x00, 0x00, 0x07,
    0xF2, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x0E, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x46, 0x7E, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x08, 0x72, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x80, 0x20, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x00, 0x00, 0x0A, 0x72, 0x00, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x2F, 0x00, 0x00, 0x05, 0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x0A, 0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x46, 0x02, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00, 0x55, 0x55, 0xD5, 0x3E,
    0x55, 0x55, 0xD5, 0x3E, 0x55, 0x55, 0xD5, 0x3E, 0x00, 0x00, 0x00, 0x00, 0x19, 0x00, 0x00, 0x05,
    0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x38, 0x00, 0x00, 0x0A, 0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00, 0x3D, 0x0A, 0x87, 0x3F, 0x3D, 0x0A, 0x87, 0x3F,
    0x3D, 0x0A, 0x87, 0x3F, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0A, 0x72, 0x00, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00,
    0xAE, 0x47, 0x61, 0xBD, 0xAE, 0x47, 0x61, 0xBD, 0xAE, 0x47, 0x61, 0xBD, 0x00, 0x00, 0x00, 0x00,
    0x1D, 0x00, 0x00, 0x0A, 0x72, 0x00, 0x10, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00,
    0x1C, 0x2E, 0x4D, 0x3B, 0x1C, 0x2E, 0x4D, 0x3B, 0x1C, 0x2E, 0x4D, 0x3B, 0x00, 0x00, 0x00, 0x00,
    0x46, 0x02, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x0A, 0x72, 0x00, 0x10, 0x00,
    0x03, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00,
    0x52, 0xB8, 0x4E, 0x41, 0x52, 0xB8, 0x4E, 0x41, 0x52, 0xB8, 0x4E, 0x41, 0x00, 0x00, 0x00, 0x00,
    0x37, 0x00, 0x00, 0x09, 0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00, 0x03, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x1D, 0x00, 0x00, 0x0A, 0x72, 0x00, 0x10, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x46, 0x02, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3F,
    0x00, 0x00, 0x80, 0x3F, 0x00, 0x00, 0x80, 0x3F, 0x00, 0x00, 0x00, 0x00, 0x31, 0x00, 0x00, 0x0A,
    0x72, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x37, 0x00, 0x00, 0x0C, 0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x46, 0x02, 0x10, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3F,
    0x00, 0x00, 0x80, 0x3F, 0x00, 0x00, 0x80, 0x3F, 0x00, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x07, 0x72, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x46, 0x02, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x31, 0x00, 0x00, 0x07, 0x12, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x3A, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x33, 0x00, 0x00, 0x07,
    0x22, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3A, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x40, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3F, 0x01, 0x00, 0x00, 0x07, 0x82, 0x20, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x1A, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0A, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x3E, 0x00, 0x00, 0x01, 0x53, 0x54, 0x41, 0x54, 0x74, 0x00, 0x00, 0x00,
    0x15, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x0D, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];

/// The conversion's shaders and pipeline state on one caller device. Its pipeline lives in
/// `state`, swapped in around each draw, so the caller's own state is never touched.
struct HdrConverter {
    /// The caller device these objects belong to.
    device: ID3D11Device,
    context1: ID3D11DeviceContext1,
    multithread: Option<ID3D11Multithread>,
    state: ID3DDeviceContextState,
    params: ID3D11Buffer,
    /// The white scale `params` holds, to skip the upload when it has not changed.
    inv_white: Option<f32>,
    _vs: ID3D11VertexShader,
    _ps: ID3D11PixelShader,
}

// SAFETY: `HdrConverter` is only ever accessed while holding `CONVERTER`'s `Mutex`, and the
// immediate context only inside `ContextScope` (the device's multithread lock), and D3D11
// devices/contexts/resources are safe to use from any thread under external mutual exclusion.
unsafe impl Send for HdrConverter {}

static CONVERTER: Mutex<Option<HdrConverter>> = Mutex::new(None);

/// Holds the device's `ID3D11Multithread` lock and swaps in the converter's context state;
/// swaps the caller's state back and releases the lock on drop (early returns included).
struct ContextScope<'a> {
    multithread: Option<&'a ID3D11Multithread>,
    context1: &'a ID3D11DeviceContext1,
    previous: Option<ID3DDeviceContextState>,
}

impl<'a> ContextScope<'a> {
    fn enter(
        multithread: Option<&'a ID3D11Multithread>,
        context1: &'a ID3D11DeviceContext1,
        state: &ID3DDeviceContextState,
    ) -> ContextScope<'a> {
        if let Some(mt) = multithread {
            // SAFETY: a live interface on the device's immediate context; paired with `Leave`
            // in `Drop`.
            unsafe { mt.Enter() };
        }
        let mut previous = None;
        // SAFETY: `context1` and `state` belong to the same device; `previous` is a valid out
        // pointer, swapped back in `Drop` under the same lock.
        unsafe { context1.SwapDeviceContextState(state, Some(&mut previous)) };
        ContextScope {
            multithread,
            context1,
            previous,
        }
    }
}

impl Drop for ContextScope<'_> {
    fn drop(&mut self) {
        if let Some(prev) = self.previous.take() {
            // SAFETY: `prev` came from `SwapDeviceContextState` on this context under the same
            // lock; restoring it returns the caller's state as it was.
            unsafe { self.context1.SwapDeviceContextState(&prev, None) };
        }
        if let Some(mt) = self.multithread {
            // SAFETY: matches `Enter` in `ContextScope::enter`.
            unsafe { mt.Leave() };
        }
    }
}

impl HdrConverter {
    /// Shaders, constant buffer and a context state with the fixed pipeline bound, on
    /// `gpu.device`. `None` without Direct3D 11.1 (`ID3D11Device1`, `ID3D11DeviceContext1`).
    fn create_for(gpu: &Gpu<'_>) -> Option<Self> {
        let device1: ID3D11Device1 = gpu.device.cast().ok()?;
        let context1: ID3D11DeviceContext1 = gpu.context.cast().ok()?;
        let multithread = gpu.context.cast::<ID3D11Multithread>().ok();
        let (mut vs, mut ps, mut params, mut state) = (None, None, None, None);
        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: 16,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        // SAFETY: a plain getter on a live device.
        let level = unsafe { gpu.device.GetFeatureLevel() };
        // SAFETY: `VS_DXBC`, `PS_DXBC` and the descriptions are valid; the out pointers are
        // live locals; `level` is the device's own feature level and `ID3D11Device::IID` the
        // interface it is used through.
        unsafe {
            gpu.device
                .CreateVertexShader(VS_DXBC, None, Some(&mut vs))
                .ok()?;
            gpu.device
                .CreatePixelShader(PS_DXBC, None, Some(&mut ps))
                .ok()?;
            gpu.device
                .CreateBuffer(&cb_desc, None, Some(&mut params))
                .ok()?;
            device1
                .CreateDeviceContextState(
                    0,
                    &[level],
                    D3D11_SDK_VERSION,
                    &ID3D11Device::IID,
                    None,
                    Some(&mut state),
                )
                .ok()?;
        }
        let (vs, ps, params, state) = (vs?, ps?, params?, state?);
        {
            let _scope = ContextScope::enter(multithread.as_ref(), &context1, &state);
            // SAFETY: every object is live on this device; the bindings stay in `state`, which
            // starts out with default state, for every later draw.
            unsafe {
                let c = gpu.context;
                c.IASetInputLayout(None);
                c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                c.VSSetShader(&vs, None);
                c.PSSetShader(&ps, None);
                c.PSSetConstantBuffers(0, Some(&[Some(params.clone())]));
            }
        }
        Some(HdrConverter {
            device: gpu.device.clone(),
            context1,
            multithread,
            state,
            params,
            inv_white: None,
            _vs: vs,
            _ps: ps,
        })
    }
}

/// A shader view of `src` for the draw. A frame without shader-resource binding is first
/// copied into a texture of its own (released once the card is done with it).
fn source_view(gpu: &Gpu<'_>, src: &ID3D11Texture2D) -> Option<ID3D11ShaderResourceView> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` is a valid out pointer.
    unsafe { src.GetDesc(&mut desc) };
    let readable = if desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0 {
        src.clone()
    } else {
        let copy = gpu
            .texture(
                desc.Width,
                desc.Height,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                Use::Shown,
                None,
            )
            .ok()?;
        // SAFETY: both textures are on `gpu.device` with the same size and format.
        unsafe {
            gpu.context
                .CopySubresourceRegion(&copy, 0, 0, 0, 0, src, 0, None)
        };
        copy
    };
    let mut view = None;
    // SAFETY: `readable` is a live shader-resource texture on `gpu.device`; a default view.
    unsafe {
        gpu.device
            .CreateShaderResourceView(&readable, None, Some(&mut view))
            .ok()?;
    }
    view
}

/// Whether `t` is a `w` x `h` `B8G8R8A8_UNORM` texture bound as both shader resource and
/// render target, ready to receive the HDR-to-SDR draw.
fn fits_target(t: &ID3D11Texture2D, w: u32, h: u32) -> bool {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `desc` is a valid out pointer.
    unsafe { t.GetDesc(&mut desc) };
    let needed = D3D11_BIND_SHADER_RESOURCE.0 as u32 | D3D11_BIND_RENDER_TARGET.0 as u32;
    (desc.Width, desc.Height, desc.Format) == (w, h, DXGI_FORMAT_B8G8R8A8_UNORM)
        && desc.BindFlags & needed == needed
}

/// Converts `src` (`DXGI_FORMAT_R16G16B16A16_FLOAT`, `w` x `h`) into a
/// `DXGI_FORMAT_B8G8R8A8_UNORM` texture on `gpu.device` with one draw on `gpu.context`,
/// isolated from the caller's state (see the module notes). Reuses `ahead` (taken) when it
/// was pre-allocated for this size with render-target + shader-resource binding, else creates
/// a new texture. With `wait`, the graphics card has finished when this returns; otherwise
/// the draw is only sent (`Flush`), as the SDR copy in `freeze::keep`. Returns `None` if GPU
/// conversion is unavailable (caller falls back to CPU [`crate::hdr::HalfToSrgb8`]) or this
/// thread does not own the context ([`Gpu::owns_context`]: the D3D lock does not protect the
/// owner's Direct2D drawing).
pub(crate) fn convert_hdr_to_sdr(
    gpu: &Gpu<'_>,
    src: &ID3D11Texture2D,
    w: u32,
    h: u32,
    sdr_white_nits: f32,
    wait: bool,
    ahead: &mut Option<ID3D11Texture2D>,
) -> Option<ID3D11Texture2D> {
    if w == 0 || h == 0 || !gpu.owns_context {
        return None;
    }
    let mut guard = CONVERTER.lock().unwrap_or_else(PoisonError::into_inner);
    let conv = converter_for(&mut guard, gpu)?;
    let out = match ahead.take_if(|t| fits_target(t, w, h)) {
        Some(t) => t,
        None => gpu
            .texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Target, None)
            .ok()?,
    };
    let mut rtv: Option<ID3D11RenderTargetView> = None;
    // SAFETY: `out` is a live render-target texture on `gpu.device`; a default view.
    unsafe {
        gpu.device
            .CreateRenderTargetView(&out, None, Some(&mut rtv))
            .ok()?;
    }
    let rtv = rtv?;
    let inv_white = 1.0 / white_scale(sdr_white_nits);
    let viewport = D3D11_VIEWPORT {
        TopLeftX: 0.0,
        TopLeftY: 0.0,
        Width: w as f32,
        Height: h as f32,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    };
    {
        // The copy of a frame without shader binding, if any, runs under the same lock.
        let _scope = ContextScope::enter(conv.multithread.as_ref(), &conv.context1, &conv.state);
        let srv = source_view(gpu, src)?;
        // SAFETY: every object is live on `gpu.device`; the constant data is the 16 bytes of
        // `params`; the views are unbound again before `_scope` restores the caller's state.
        unsafe {
            let c = gpu.context;
            if conv.inv_white != Some(inv_white) {
                let cb_data: [f32; 4] = [inv_white, 0.0, 0.0, 0.0];
                c.UpdateSubresource(&conv.params, 0, None, cb_data.as_ptr().cast(), 0, 0);
                conv.inv_white = Some(inv_white);
            }
            c.PSSetShaderResources(0, Some(&[Some(srv)]));
            c.RSSetViewports(Some(&[viewport]));
            c.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            c.Draw(3, 0);
            c.OMSetRenderTargets(Some(&[None]), None);
            c.PSSetShaderResources(0, Some(&[None]));
        }
    }
    if wait {
        gpu.wait().ok()?;
    } else {
        // SAFETY: a plain call on the immediate context (protected for use from more than one
        // thread where that happens).
        unsafe { gpu.context.Flush() };
    }
    Some(out)
}

/// The converter on `gpu.device`, made now if there is none on it yet (one on an older
/// device is dropped first).
fn converter_for<'a>(
    slot: &'a mut Option<HdrConverter>,
    gpu: &Gpu<'_>,
) -> Option<&'a mut HdrConverter> {
    if !slot
        .as_ref()
        .is_some_and(|c| c.device.as_raw() == gpu.device.as_raw())
    {
        *slot = None;
        *slot = HdrConverter::create_for(gpu);
    }
    slot.as_mut()
}

/// Side of the picture [`warm`] converts once.
const WARM_SIDE: u32 = 8;

/// Makes the converter on `device` ahead of the first HDR capture, so that capture does not
/// make its shaders, buffer and context state on the key's path, then converts one tiny
/// picture (sent, not waited for): drivers finish a shader at its first draw. Measured on
/// 2026-12-11 (4K, provisional): the first capture's conversion 3.7 ms on the CPU and 3.1 ms
/// on the graphics card without this, 0.3 ms and 1.7 ms with it; this costs 5 ms and about
/// 0.6 MB that the first HDR capture would take anyway. Call it on the thread that draws on
/// the device's immediate context (the pipeline is bound there, inside the converter's own
/// context state). True when the converter is ready.
pub(crate) fn warm(device: &ID3D11Device) -> bool {
    // SAFETY: a plain getter on a live device.
    let Ok(context) = (unsafe { device.GetImmediateContext() }) else {
        return false;
    };
    let gpu = Gpu {
        device,
        context: &context,
        owns_context: true,
    };
    let made = {
        let mut guard = CONVERTER.lock().unwrap_or_else(PoisonError::into_inner);
        converter_for(&mut guard, &gpu).is_some()
    };
    let black = [0u8; (WARM_SIDE * WARM_SIDE * 8) as usize];
    made && gpu
        .texture(
            WARM_SIDE,
            WARM_SIDE,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            Use::Shown,
            Some(&black),
        )
        .ok()
        .and_then(|src| {
            convert_hdr_to_sdr(&gpu, &src, WARM_SIDE, WARM_SIDE, 80.0, false, &mut None)
        })
        .is_some()
}

/// Drops the converter when its device was removed, so a lost device is not kept alive until
/// the next HDR capture. The converter on a live device holds only shaders and a 16-byte
/// buffer, so it stays.
pub(crate) fn trim_idle() {
    let mut guard = CONVERTER.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: a plain getter on a live device.
    let removed = guard
        .as_ref()
        .is_some_and(|c| unsafe { c.device.GetDeviceRemovedReason() }.is_err());
    if removed {
        *guard = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdr::HalfToSrgb8;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_SUBRESOURCE_DATA, D3D11CreateDevice, ID3D11DeviceContext,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    /// A hardware device as the renderer makes it (BGRA support, multithread protected), or
    /// `None` without a hardware adapter.
    fn hardware_device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        let levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let (mut dev, mut ctx) = (None, None);
        // SAFETY: plain device creation; the out pointers are live locals.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                Some(&mut ctx),
            )
        }
        .ok()?;
        let (dev, ctx) = (dev?, ctx?);
        if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
            // SAFETY: a plain setter on a live context.
            let _ = unsafe { mt.SetMultithreadProtected(true) };
        }
        Some((dev, ctx))
    }

    fn f32_to_half_bits(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xff) as i32;
        let frac = bits & 0x007f_ffff;
        if exp == 0xff {
            return sign | 0x7c00 | if frac != 0 { 0x0200 } else { 0 };
        }
        let half_exp = exp - 127 + 15;
        if half_exp >= 0x1f {
            return sign | 0x7c00;
        }
        if half_exp <= 0 {
            if half_exp < -10 {
                return sign;
            }
            let mant = (frac | 0x0080_0000) >> (1 - half_exp + 13);
            return sign | (mant as u16);
        }
        sign | ((half_exp as u16) << 10) | ((frac >> 13) as u16)
    }

    /// The picture matches the CPU conversion, read through a shader view of the frame and
    /// through the copy made for a frame without shader binding. The conversion is only sent;
    /// the read-back's map waits for it with no deadline, so a loaded machine where the card
    /// takes longer than `GPU_WAIT` slows the test down instead of failing it.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn gpu_hdr_to_sdr_matches_cpu_within_one_lsb() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((dev, ctx)) = hardware_device() else {
            return;
        };
        let gpu = Gpu {
            device: &dev,
            context: &ctx,
            owns_context: true,
        };
        let (w, h) = (64u32, 16u32);
        let mut half_bytes = Vec::with_capacity((w * h * 8) as usize);
        for y in 0..h {
            for x in 0..w {
                let (r, g, b, a) = match y {
                    0..=3 => {
                        let t = x as f32 / (w - 1) as f32;
                        (t * 4.0, t * 2.0, t * 0.5, 1.0)
                    }
                    4..=7 => {
                        let t = (x as f32 / (w - 1) as f32) * 0.02;
                        (t, t * 3.0, t * 0.2, 0.5)
                    }
                    8..=11 => {
                        let t = (x as f32 / (w - 1) as f32) * 16.0 - 2.0;
                        (t, -t, t * 0.25, (x as f32) / (w - 1) as f32)
                    }
                    _ => match x % 4 {
                        0 => (f32::NAN, 0.5, 1.0, 1.0),
                        1 => (f32::INFINITY, f32::NEG_INFINITY, 0.0, f32::NAN),
                        2 => (0.0, 100.0, -5.0, 2.0),
                        _ => (0.003_130_8, 0.003_130_9, 0.5, -0.5),
                    },
                };
                for c in [r, g, b, a] {
                    half_bytes.extend_from_slice(&f32_to_half_bits(c).to_le_bytes());
                }
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: half_bytes.as_ptr().cast(),
            SysMemPitch: w * 8,
            SysMemSlicePitch: 0,
        };
        let mut readable = None;
        let mut unbound = None;
        let unbound_desc = D3D11_TEXTURE2D_DESC {
            BindFlags: 0,
            ..desc
        };
        // SAFETY: `half_bytes` has `h` rows of `w * 8` bytes.
        unsafe {
            dev.CreateTexture2D(&desc, Some(&init), Some(&mut readable))
                .unwrap();
            dev.CreateTexture2D(&unbound_desc, Some(&init), Some(&mut unbound))
                .unwrap();
        }

        for (src, nits) in [
            (readable.as_ref().unwrap(), 80.0_f32),
            (readable.as_ref().unwrap(), 200.0),
            (unbound.as_ref().unwrap(), 240.0),
            (readable.as_ref().unwrap(), 400.0),
        ] {
            let out = convert_hdr_to_sdr(&gpu, src, w, h, nits, false, &mut None)
                .expect("hardware HDR-to-SDR conversion should succeed");
            let area = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            let staged = gpu
                .stage(&out, &area, DXGI_FORMAT_B8G8R8A8_UNORM)
                .unwrap()
                .unwrap();
            let got = staged
                .map_rows(true, |data, pitch| {
                    let mut out = Vec::with_capacity((w * h * 4) as usize);
                    for y in 0..h as usize {
                        out.extend_from_slice(&data[y * pitch..y * pitch + (w * 4) as usize]);
                    }
                    out
                })
                .unwrap()
                .unwrap();

            let table = HalfToSrgb8::new(nits);
            let mut expected = vec![0u8; (w * h * 4) as usize];
            for y in 0..h as usize {
                let s = &half_bytes[y * (w * 8) as usize..(y + 1) * (w * 8) as usize];
                let d = &mut expected[y * (w * 4) as usize..(y + 1) * (w * 4) as usize];
                table.convert_row(s, d);
            }
            for (i, (&g, &e)) in got.iter().zip(&expected).enumerate() {
                let diff = g.abs_diff(e);
                assert!(
                    diff <= 1,
                    "nits={nits} byte {i} (px {}, ch {}): gpu={g}, cpu={e}, diff={diff}",
                    i / 4,
                    i % 4
                );
            }
        }
        trim_idle();
    }

    /// The conversion runs on the caller's immediate context and leaves its pipeline state as
    /// it found it: what Direct2D bound before is still bound after.
    #[test]
    fn conversion_keeps_the_callers_context_state() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((dev, ctx)) = hardware_device() else {
            return;
        };
        let gpu = Gpu {
            device: &dev,
            context: &ctx,
            owns_context: true,
        };
        let desc = |format, bind: u32| D3D11_TEXTURE2D_DESC {
            Width: 32,
            Height: 8,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            ..Default::default()
        };
        let both = (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32;
        let (mut src, mut shown, mut target) = (None, None, None);
        let (mut my_srv, mut my_rtv) = (None, None);
        // SAFETY: valid descriptions on a live device; the out pointers are live locals.
        unsafe {
            dev.CreateTexture2D(
                &desc(
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ),
                None,
                Some(&mut src),
            )
            .unwrap();
            for t in [&mut shown, &mut target] {
                dev.CreateTexture2D(&desc(DXGI_FORMAT_B8G8R8A8_UNORM, both), None, Some(t))
                    .unwrap();
            }
            dev.CreateShaderResourceView(shown.as_ref().unwrap(), None, Some(&mut my_srv))
                .unwrap();
            dev.CreateRenderTargetView(target.as_ref().unwrap(), None, Some(&mut my_rtv))
                .unwrap();
        }
        let (my_srv, my_rtv) = (my_srv.unwrap(), my_rtv.unwrap());
        let my_viewport = D3D11_VIEWPORT {
            TopLeftX: 3.0,
            TopLeftY: 5.0,
            Width: 7.0,
            Height: 2.0,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        // SAFETY: live objects of this device, bound as the caller would.
        unsafe {
            ctx.PSSetShaderResources(1, Some(&[Some(my_srv.clone())]));
            ctx.OMSetRenderTargets(Some(&[Some(my_rtv.clone())]), None);
            ctx.RSSetViewports(Some(&[my_viewport]));
        }

        let out = convert_hdr_to_sdr(&gpu, src.as_ref().unwrap(), 32, 8, 200.0, false, &mut None);
        assert!(
            out.is_some(),
            "the conversion should run on the caller's device"
        );

        let mut srvs = [None, None];
        let mut rtvs = [None];
        let mut count = 1u32;
        let mut viewports = [D3D11_VIEWPORT::default()];
        // SAFETY: plain getters on a live context into arrays of the sizes given.
        unsafe {
            ctx.PSGetShaderResources(0, Some(&mut srvs));
            ctx.OMGetRenderTargets(Some(&mut rtvs), None);
            ctx.RSGetViewports(&mut count, Some(viewports.as_mut_ptr()));
        }
        assert!(srvs[0].is_none(), "slot 0 was empty before");
        assert_eq!(
            srvs[1].as_ref().map(Interface::as_raw),
            Some(my_srv.as_raw())
        );
        assert_eq!(
            rtvs[0].as_ref().map(Interface::as_raw),
            Some(my_rtv.as_raw())
        );
        assert_eq!((count, viewports[0]), (1, my_viewport));
        let mut ps = None;
        // SAFETY: a plain getter on a live context.
        unsafe { ctx.PSGetShader(&mut ps, None, None) };
        assert!(
            ps.is_none(),
            "the converter's pixel shader must not stay bound"
        );
    }

    /// Off the context's own thread (the clean worker) an HDR frame is only copied, and the
    /// owner converts the copy to the same pixels as a conversion on its own thread. Nothing
    /// is waited for with a deadline (the read-back's map waits), as in the test above.
    #[test]
    fn worker_copies_hdr_and_the_owner_converts_it() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((dev, ctx)) = hardware_device() else {
            return;
        };
        let owner = Gpu {
            device: &dev,
            context: &ctx,
            owns_context: true,
        };
        let worker = Gpu {
            owns_context: false,
            ..owner
        };
        let (w, h) = (16u32, 4u32);
        let half: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let v = i as f32 / 16.0;
                [v, v * 0.5, 2.0, 1.0]
            })
            .flat_map(|c| f32_to_half_bits(c).to_le_bytes())
            .collect();
        let src = owner
            .texture(
                w,
                h,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                Use::Shown,
                Some(&half),
            )
            .unwrap();

        let shot =
            crate::freeze::keep_half_float(&worker, &src, w, h, 200.0, false, &mut None).unwrap();
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid out pointer.
        unsafe { shot.texture().GetDesc(&mut desc) };
        assert_eq!(
            desc.Format, DXGI_FORMAT_R16G16B16A16_FLOAT,
            "the worker only copies"
        );

        let finished = crate::freeze::finish_shot(&owner, shot).unwrap();
        let direct =
            crate::freeze::keep_half_float(&owner, &src, w, h, 200.0, false, &mut None).unwrap();
        let area = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: w,
            bottom: h,
            back: 1,
        };
        let read = |t: &ID3D11Texture2D| {
            owner
                .stage(t, &area, DXGI_FORMAT_B8G8R8A8_UNORM)
                .unwrap()
                .unwrap()
                .map_rows(true, |data, pitch| {
                    (0..h as usize)
                        .flat_map(|y| data[y * pitch..y * pitch + (w * 4) as usize].to_vec())
                        .collect::<Vec<u8>>()
                })
                .unwrap()
                .unwrap()
        };
        assert_eq!(read(finished.texture()), read(direct.texture()));
    }

    #[test]
    fn convert_hdr_to_sdr_reuses_warm_target_texture_and_rejects_mismatched_one() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((dev, ctx)) = hardware_device() else {
            return;
        };
        let gpu = Gpu {
            device: &dev,
            context: &ctx,
            owns_context: true,
        };
        let (w, h) = (16u32, 4u32);
        let half: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let v = i as f32 / 16.0;
                [v, v * 0.5, 1.5, 1.0]
            })
            .flat_map(|c| f32_to_half_bits(c).to_le_bytes())
            .collect();
        let src = gpu
            .texture(
                w,
                h,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                Use::Shown,
                Some(&half),
            )
            .unwrap();
        let fresh = convert_hdr_to_sdr(&gpu, &src, w, h, 200.0, false, &mut None).unwrap();

        // Matching warm render-target texture is taken and reused in-place.
        let warm = gpu
            .texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Target, None)
            .unwrap();
        let warm_raw = warm.as_raw();
        let mut ahead = Some(warm);
        let reused = convert_hdr_to_sdr(&gpu, &src, w, h, 200.0, false, &mut ahead).unwrap();
        assert!(ahead.is_none(), "warm render target must be consumed");
        assert_eq!(
            reused.as_raw(),
            warm_raw,
            "warm render target must be reused without allocating a new texture"
        );

        // A shader-resource-only (`Use::Shown`) texture lacks RENDER_TARGET and is left alone.
        let shown_only = gpu
            .texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Shown, None)
            .unwrap();
        let shown_raw = shown_only.as_raw();
        let mut wrong_bind = Some(shown_only);
        let fallback = convert_hdr_to_sdr(&gpu, &src, w, h, 200.0, false, &mut wrong_bind).unwrap();
        assert!(wrong_bind.is_some(), "non-target texture must not be taken");
        assert_ne!(fallback.as_raw(), shown_raw);

        // Wrong dimensions are also rejected cleanly.
        let wrong_sz_tex = gpu
            .texture(w + 4, h, DXGI_FORMAT_B8G8R8A8_UNORM, Use::Target, None)
            .unwrap();
        let wrong_sz_raw = wrong_sz_tex.as_raw();
        let mut wrong_sz = Some(wrong_sz_tex);
        let fallback_sz =
            convert_hdr_to_sdr(&gpu, &src, w, h, 200.0, false, &mut wrong_sz).unwrap();
        assert!(wrong_sz.is_some(), "wrong-sized texture must not be taken");
        assert_ne!(fallback_sz.as_raw(), wrong_sz_raw);

        // Reused texture holds identical pixels to fresh conversion.
        let area = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: w,
            bottom: h,
            back: 1,
        };
        let read = |t: &ID3D11Texture2D| {
            gpu.stage(t, &area, DXGI_FORMAT_B8G8R8A8_UNORM)
                .unwrap()
                .unwrap()
                .map_rows(true, |data, pitch| {
                    (0..h as usize)
                        .flat_map(|y| data[y * pitch..y * pitch + (w * 4) as usize].to_vec())
                        .collect::<Vec<u8>>()
                })
                .unwrap()
                .unwrap()
        };
        let want = read(&fresh);
        assert_eq!(read(&reused), want);
        assert_eq!(read(&fallback), want);
        assert_eq!(read(&fallback_sz), want);
    }

    /// The warm-up makes the converter on the device it is given (replacing one on another
    /// device), so the first HDR capture on it finds it made.
    #[test]
    fn warm_makes_the_converter_on_the_device() {
        let _serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (Some((first, _)), Some((second, _))) = (hardware_device(), hardware_device()) else {
            return;
        };
        let on = |dev: &ID3D11Device| {
            CONVERTER
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .is_some_and(|c| c.device.as_raw() == dev.as_raw())
        };
        assert!(warm(&first));
        assert!(on(&first));
        assert!(warm(&second));
        assert!(on(&second) && !on(&first));
    }
}
