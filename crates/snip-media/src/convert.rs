//! Frames on the graphics card: one draw that takes a part of a captured texture, scales it
//! into a part of a BGRA texture and, for an HDR capture, turns scRGB into sRGB with the
//! monitor's SDR white level. The maths are those of `snip_capture::scrgb_to_srgb8`: divide by
//! SDR white, clip each channel to 0..1 (NaN to 0), sRGB curve, round to a byte.

#![allow(unsafe_code)]

use std::cell::Cell;

use snip_geometry::Rect;
use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BUFFER_DESC, D3D11_COMPARISON_NEVER,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
    ID3D11Buffer, ID3D11Device, ID3D11Device1, ID3D11DeviceContext, ID3D11DeviceContext1,
    ID3D11Multithread, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, ID3DDeviceContextState,
};
use windows::core::Interface;

use crate::device::{GraphicsDevice, MediaError, dev_err};

/// scRGB 1.0 in nits.
const SCRGB_ONE_NITS: f32 = 80.0;

/// The two shaders of `convert.hlsl`, compiled (`vs_4_0` and `ps_4_0`, optimisation level 3)
/// and embedded: compiling at run time took `d3dcompiler_47.dll` (~4.5 MB) into every start
/// of facet-video. Aligned to four bytes, as the compiler's own blobs are.
static VS_CODE: &Aligned<[u8]> = &Aligned(*include_bytes!("convert_vs.dxbc"));
static PS_CODE: &Aligned<[u8]> = &Aligned(*include_bytes!("convert_ps.dxbc"));

#[repr(C, align(4))]
struct Aligned<B: ?Sized>(B);

/// The constant buffer, laid out as `Params` (three 16-byte registers).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Params {
    origin: [f32; 2],
    step: [f32; 2],
    dst_origin: [f32; 2],
    src_size: [f32; 2],
    src_end: [f32; 2],
    white: f32,
    filtered: f32,
}

impl Params {
    fn to_bits(self) -> [u32; 12] {
        [
            self.origin[0].to_bits(),
            self.origin[1].to_bits(),
            self.step[0].to_bits(),
            self.step[1].to_bits(),
            self.dst_origin[0].to_bits(),
            self.dst_origin[1].to_bits(),
            self.src_size[0].to_bits(),
            self.src_size[1].to_bits(),
            self.src_end[0].to_bits(),
            self.src_end[1].to_bits(),
            self.white.to_bits(),
            self.filtered.to_bits(),
        ]
    }
}

/// The scRGB value that is SDR white for `sdr_white_nits`; a value that is not a positive
/// number counts as 80 nits, as in `snip_capture::scrgb_to_srgb8`.
pub(crate) fn white_scale(sdr_white_nits: f32) -> f32 {
    if sdr_white_nits.is_finite() && sdr_white_nits > 0.0 {
        sdr_white_nits / SCRGB_ONE_NITS
    } else {
        1.0
    }
}

/// RAII guard that acquires `ID3D11Multithread::Enter` and swaps in an isolated
/// `ID3DDeviceContextState`, restoring the previous context state and releasing the lock on
/// drop (even on early return or panic) so shader/blend state changes never leak to callers
/// sharing the same `ID3D11Device` (such as Direct2D).
struct ContextScope<'a> {
    multithread: Option<&'a ID3D11Multithread>,
    context1: Option<&'a ID3D11DeviceContext1>,
    previous: Option<ID3DDeviceContextState>,
}

impl<'a> ContextScope<'a> {
    fn enter(
        multithread: Option<&'a ID3D11Multithread>,
        context1: Option<&'a ID3D11DeviceContext1>,
        state: Option<&ID3DDeviceContextState>,
    ) -> ContextScope<'a> {
        if let Some(mt) = multithread {
            // SAFETY: `multithread` is a live interface on the device's immediate context; paired
            // with `Leave` in `Drop`.
            unsafe { mt.Enter() };
        }
        let mut previous = None;
        if let (Some(c1), Some(s)) = (context1, state) {
            // SAFETY: `c1` and `s` are live objects of the same device; `previous` is a valid
            // out pointer and is swapped back in `Drop` while still holding `multithread`.
            unsafe { c1.SwapDeviceContextState(s, Some(&mut previous)) };
        }
        ContextScope {
            multithread,
            context1,
            previous,
        }
    }
}

impl Drop for ContextScope<'_> {
    fn drop(&mut self) {
        if let (Some(c1), Some(prev)) = (self.context1, self.previous.take()) {
            // SAFETY: `prev` was returned by `SwapDeviceContextState` on `c1` under the same
            // multithread lock; restoring it returns the immediate context to its prior state.
            unsafe { c1.SwapDeviceContextState(&prev, None) };
        }
        if let Some(mt) = self.multithread {
            // SAFETY: matches `Enter` in `ContextScope::enter`.
            unsafe { mt.Leave() };
        }
    }
}

/// The draw's shaders and states on one device.
pub(crate) struct Converter {
    context: ID3D11DeviceContext,
    context1: Option<ID3D11DeviceContext1>,
    state: Option<ID3DDeviceContextState>,
    multithread: Option<ID3D11Multithread>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    params: ID3D11Buffer,
    last_params: Cell<Option<[u32; 12]>>,
    #[cfg(test)]
    params_uploads: Cell<usize>,
}

impl Converter {
    /// Creates the shaders and states on `device`.
    pub(crate) fn new(d: &ID3D11Device) -> Result<Converter, MediaError> {
        let (vs_code, ps_code) = (&VS_CODE.0, &PS_CODE.0);
        let (mut vs, mut ps, mut sampler, mut params) = (None, None, None, None);
        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let buffer_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<Params>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        // SAFETY: the bytecode is the compiler's output (checked by a test); the descriptions
        // and out pointers are valid for each call.
        unsafe {
            d.CreateVertexShader(vs_code, None, Some(&mut vs))
                .map_err(|e| dev_err("CreateVertexShader", &e))?;
            d.CreatePixelShader(ps_code, None, Some(&mut ps))
                .map_err(|e| dev_err("CreatePixelShader", &e))?;
            d.CreateSamplerState(&sampler_desc, Some(&mut sampler))
                .map_err(|e| dev_err("CreateSamplerState", &e))?;
            d.CreateBuffer(&buffer_desc, None, Some(&mut params))
                .map_err(|e| dev_err("CreateBuffer", &e))?;
        }
        // SAFETY: a plain getter on a live device.
        let context =
            unsafe { d.GetImmediateContext() }.map_err(|e| dev_err("GetImmediateContext", &e))?;
        let context1 = context.cast::<ID3D11DeviceContext1>().ok();
        let state = if let (Some(d1), true) = (d.cast::<ID3D11Device1>().ok(), context1.is_some()) {
            // SAFETY: `d` is a live device.
            let level = unsafe { d.GetFeatureLevel() };
            let mut state = None;
            // SAFETY: `d1` is a live device; `level` is its own feature level,
            // `ID3D11Device::IID` is static, and `state` is a valid out pointer.
            unsafe {
                d1.CreateDeviceContextState(
                    0,
                    &[level],
                    D3D11_SDK_VERSION,
                    &ID3D11Device::IID,
                    None,
                    Some(&mut state),
                )
            }
            .ok()
            .and(state)
        } else {
            None
        };
        let multithread = context.cast::<ID3D11Multithread>().ok();
        let missing = || MediaError::Unsupported("Direct3D returned no object");
        let vs = vs.ok_or_else(missing)?;
        let ps = ps.ok_or_else(missing)?;
        let sampler = sampler.ok_or_else(missing)?;
        let params = params.ok_or_else(missing)?;
        if state.is_some() {
            let _scope =
                ContextScope::enter(multithread.as_ref(), context1.as_ref(), state.as_ref());
            // SAFETY: every object is live on this device; `ID3DDeviceContextState` retains
            // all invariant pipeline bindings across subsequent swaps, avoiding 10 COM calls
            // per frame in `Converter::draw`.
            unsafe {
                context.IASetInputLayout(None);
                context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                context.VSSetShader(&vs, None);
                context.GSSetShader(None, None);
                context.PSSetShader(&ps, None);
                context.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
                context.PSSetConstantBuffers(0, Some(&[Some(params.clone())]));
                context.RSSetState(None);
                context.OMSetBlendState(None, None, u32::MAX);
                context.OMSetDepthStencilState(None, 0);
            }
        }
        Ok(Converter {
            context,
            context1,
            state,
            multithread,
            vs,
            ps,
            sampler,
            params,
            last_params: Cell::new(None),
            #[cfg(test)]
            params_uploads: Cell::new(0),
        })
    }

    /// Draws `src_area` of the texture behind `src` (of size `src_size`) into `dst_area` of
    /// the BGRA render target behind `dst`, scaled when the sizes differ. With
    /// `sdr_white_nits`, the source holds scRGB and is converted. Leaves the rest of the
    /// target as it is.
    pub(crate) fn draw(
        &self,
        src: &ID3D11ShaderResourceView,
        src_size: (u32, u32),
        src_area: Rect,
        dst: &ID3D11RenderTargetView,
        dst_area: Rect,
        sdr_white_nits: Option<f32>,
    ) {
        if src_area.is_empty() || dst_area.is_empty() {
            return;
        }
        let scaled = src_area.size() != dst_area.size();
        let p = Params {
            origin: [src_area.left as f32, src_area.top as f32],
            step: [
                src_area.width() as f32 / dst_area.width() as f32,
                src_area.height() as f32 / dst_area.height() as f32,
            ],
            dst_origin: [dst_area.left as f32, dst_area.top as f32],
            src_size: [src_size.0 as f32, src_size.1 as f32],
            src_end: [src_area.right as f32, src_area.bottom as f32],
            white: sdr_white_nits.map_or(0.0, white_scale),
            filtered: if scaled { 1.0 } else { 0.0 },
        };
        let viewport = D3D11_VIEWPORT {
            TopLeftX: dst_area.left as f32,
            TopLeftY: dst_area.top as f32,
            Width: dst_area.width() as f32,
            Height: dst_area.height() as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let _scope = ContextScope::enter(
            self.multithread.as_ref(),
            self.context1.as_ref(),
            self.state.as_ref(),
        );
        let bits = p.to_bits();
        let needs_upload = self.last_params.get() != Some(bits);
        // SAFETY: every object is live and made on this device; the constant data is a
        // `Params` of the buffer's size; the views are unbound again before `_scope` drops
        // and restores the prior device context state and releases the multithread lock.
        unsafe {
            let c = &self.context;
            if needs_upload {
                c.UpdateSubresource(&self.params, 0, None, (&raw const p).cast(), 0, 0);
                self.last_params.set(Some(bits));
                #[cfg(test)]
                self.params_uploads.set(self.params_uploads.get() + 1);
            }
            if self.state.is_none() {
                c.IASetInputLayout(None);
                c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                c.VSSetShader(&self.vs, None);
                c.GSSetShader(None, None);
                c.PSSetShader(&self.ps, None);
                c.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
                c.PSSetConstantBuffers(0, Some(&[Some(self.params.clone())]));
                c.RSSetState(None);
                c.OMSetBlendState(None, None, u32::MAX);
                c.OMSetDepthStencilState(None, 0);
            }
            c.PSSetShaderResources(0, Some(&[Some(src.clone())]));
            c.RSSetViewports(Some(&[viewport]));
            c.OMSetRenderTargets(Some(&[Some(dst.clone())]), None);
            c.Draw(3, 0);
            c.OMSetRenderTargets(Some(&[None]), None);
            c.PSSetShaderResources(0, Some(&[None]));
        }
    }
}

/// A texture's description.
pub(crate) fn texture_desc(t: &ID3D11Texture2D) -> D3D11_TEXTURE2D_DESC {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: a plain getter on a live texture.
    unsafe { t.GetDesc(&mut desc) };
    desc
}

/// A view of the whole texture for reading in a shader.
pub(crate) fn shader_view(
    device: &ID3D11Device,
    t: &ID3D11Texture2D,
) -> Result<ID3D11ShaderResourceView, MediaError> {
    let mut v = None;
    // SAFETY: `t` is a live texture on `device`; a default view of its whole first mip.
    unsafe { device.CreateShaderResourceView(t, None, Some(&mut v)) }
        .map_err(|e| dev_err("CreateShaderResourceView", &e))?;
    v.ok_or(MediaError::Unsupported("no shader view"))
}

/// A view of the whole texture for drawing into.
pub(crate) fn target_view(
    device: &ID3D11Device,
    t: &ID3D11Texture2D,
) -> Result<ID3D11RenderTargetView, MediaError> {
    let mut v = None;
    // SAFETY: `t` is a live render-target texture on `device`; a default view.
    unsafe { device.CreateRenderTargetView(t, None, Some(&mut v)) }
        .map_err(|e| dev_err("CreateRenderTargetView", &e))?;
    v.ok_or(MediaError::Unsupported("no render target view"))
}

/// Converts the scRGB picture in `src_fp16` (`R16G16B16A16_FLOAT`, a shader resource) to
/// sRGB in `dst_bgra` (`B8G8R8A8_UNORM`, a render target), pixel for pixel from the top-left
/// corner over the smaller of the two, on the graphics card. `sdr_white_nits` is the
/// monitor's SDR white level. Builds the shaders and views for this one call: for a stream
/// of frames, `Source` keeps its own.
pub fn hdr_to_sdr(
    device: &GraphicsDevice,
    src_fp16: &ID3D11Texture2D,
    sdr_white_nits: f32,
    dst_bgra: &ID3D11Texture2D,
) -> Result<(), MediaError> {
    let (s, d) = (texture_desc(src_fp16), texture_desc(dst_bgra));
    let area = Rect {
        left: 0,
        top: 0,
        right: s.Width.min(d.Width) as i32,
        bottom: s.Height.min(d.Height) as i32,
    };
    let src = shader_view(device.device(), src_fp16)?;
    let dst = target_view(device.device(), dst_bgra)?;
    Converter::new(device.device())?.draw(
        &src,
        (s.Width, s.Height),
        area,
        &dst,
        area,
        Some(sdr_white_nits),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::core::{PCSTR, s};

    use super::*;

    #[test]
    fn white_scale_follows_the_oracle() {
        assert_eq!(white_scale(80.0), 1.0);
        assert_eq!(white_scale(200.0), 2.5);
        assert_eq!(white_scale(0.0), 1.0);
        assert_eq!(white_scale(f32::NAN), 1.0);
    }

    /// The embedded bytecode is `convert.hlsl` compiled now, by the same compiler and flags
    /// the product used before it embedded it. After a change to the source, run this test
    /// once with `FACET_WRITE_SHADERS=1` set: it writes the new bytecode beside the source.
    #[test]
    fn the_embedded_bytecode_is_the_sources() {
        let vs = compile(s!("vs"), s!("vs_4_0"));
        let ps = compile(s!("ps"), s!("ps_4_0"));
        if std::env::var_os("FACET_WRITE_SHADERS").is_some() {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
            std::fs::write(dir.join("convert_vs.dxbc"), &vs).unwrap();
            std::fs::write(dir.join("convert_ps.dxbc"), &ps).unwrap();
        }
        assert!(
            vs == VS_CODE.0 && ps == PS_CODE.0,
            "convert.hlsl changed: write its bytecode again (FACET_WRITE_SHADERS=1)"
        );
    }

    /// `Converter::draw` must isolate its `OMSetBlendState(None)` inside its own
    /// `ID3DDeviceContextState` so any caller sharing the device (such as Direct2D) keeps
    /// its bound blend state intact.
    #[test]
    fn converter_draw_preserves_caller_blend_state() {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC,
            D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
            D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_USAGE_DEFAULT,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
        };

        let g = GraphicsDevice::new().expect("graphics device");
        let dev = g.device();
        // SAFETY: plain getter on a live test device.
        let ctx = unsafe { dev.GetImmediateContext() }.expect("immediate context");

        let rt_blend = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend_desc = D3D11_BLEND_DESC::default();
        blend_desc.RenderTarget[0] = rt_blend;
        let mut blend = None;
        // SAFETY: `blend_desc` and out pointer `blend` are valid for the call.
        unsafe { dev.CreateBlendState(&blend_desc, Some(&mut blend)) }.expect("CreateBlendState");
        let blend = blend.expect("blend state");

        let make_tex = |format, bind| {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 16,
                Height: 16,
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
            let mut t = None;
            // SAFETY: `desc` and out pointer `t` are valid for the call.
            unsafe { dev.CreateTexture2D(&desc, None, Some(&mut t)) }.expect("CreateTexture2D");
            t.expect("texture")
        };
        let src = make_tex(
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D11_BIND_SHADER_RESOURCE.0 as u32,
        );
        let dst = make_tex(
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_BIND_RENDER_TARGET.0 as u32,
        );

        let factor = [0.25f32, 0.5, 0.75, 1.0];
        // SAFETY: `blend` and `factor` are valid for the call on a live test context.
        unsafe { ctx.OMSetBlendState(&blend, Some(&factor), 0x00ff_ffff) };

        // Two consecutive draws exercise the pre-bound `ID3DDeviceContextState` across swaps.
        let conv = Converter::new(dev).expect("Converter::new");
        let srv = shader_view(dev, &src).expect("shader_view");
        let rtv = target_view(dev, &dst).expect("target_view");
        let area = Rect {
            left: 0,
            top: 0,
            right: 16,
            bottom: 16,
        };
        conv.draw(&srv, (16, 16), area, &rtv, area, Some(80.0));
        assert_eq!(conv.params_uploads.get(), 1);
        // Identical geometry & white level on the next frame skips `UpdateSubresource`.
        conv.draw(&srv, (16, 16), area, &rtv, area, Some(80.0));
        assert_eq!(conv.params_uploads.get(), 1);
        // Changed white level uploads the updated constant buffer.
        conv.draw(&srv, (16, 16), area, &rtv, area, Some(200.0));
        assert_eq!(conv.params_uploads.get(), 2);

        let mut got_blend = None;
        let mut got_factor = [0.0f32; 4];
        let mut got_mask = 0u32;
        // SAFETY: all out pointers are valid stack locals for the call.
        unsafe {
            ctx.OMGetBlendState(
                Some(&mut got_blend),
                Some(&mut got_factor),
                Some(&mut got_mask),
            );
        }
        assert_eq!(
            got_blend.as_ref().map(Interface::as_raw),
            Some(blend.as_raw()),
            "Converter::draw must not clobber the caller's bound ID3D11BlendState"
        );
        assert_eq!(got_mask, 0x00ff_ffff);
    }

    fn compile(entry: PCSTR, target: PCSTR) -> Vec<u8> {
        let source = include_str!("convert.hlsl");
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source pointer and length describe `source`; the names are
        // NUL-terminated literals; both out pointers are valid for the call.
        let done = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                s!("facet-convert"),
                None,
                None,
                entry,
                target,
                D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        let bytes = |b: &ID3DBlob| {
            // SAFETY: the blob owns `GetBufferSize` bytes at `GetBufferPointer` while it lives.
            unsafe {
                std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
                    .to_vec()
            }
        };
        if let Err(e) = done {
            let text = errors.map(|b| bytes(&b)).unwrap_or_default();
            panic!(
                "shader compile failed: {e}: {}",
                String::from_utf8_lossy(&text)
            );
        }
        bytes(&code.unwrap())
    }
}
