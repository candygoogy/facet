//! Watching the primary monitor with Desktop Duplication, to tell when a pixel changes on
//! the screen and when that frame was presented. Only single pixels of frames that show the
//! test pattern (or an overlay over it) are read; nothing is kept.

use snip_geometry::Size;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

/// A duplication of the primary monitor (the one at 0,0).
pub struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    dup: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    fixed_probe: bool,
}

fn err(what: &str) -> impl FnOnce(windows::core::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// Opened D3D11 device and Desktop Duplication handles for the primary monitor (0,0).
pub(crate) struct PrimaryDuplication {
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    pub(crate) output: IDXGIOutput1,
    pub(crate) dup: IDXGIOutputDuplication,
    pub(crate) size: (u32, u32),
}

/// Opens Desktop Duplication on the primary monitor with `D3D11_CREATE_DEVICE_BGRA_SUPPORT`
/// plus any caller-specified `extra_flags`.
pub(crate) fn open_primary(
    extra_flags: D3D11_CREATE_DEVICE_FLAG,
) -> Result<PrimaryDuplication, String> {
    // SAFETY: plain factory creation.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(err("CreateDXGIFactory1"))?;
    let (adapter, output, size) = find_primary(&factory)?;
    let (mut device, mut context) = (None, None);
    // SAFETY: the out pointers are live locals; the adapter is valid.
    unsafe {
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | extra_flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(err("D3D11CreateDevice"))?;
    let device = device.ok_or("D3D11CreateDevice gave no device")?;
    let context = context.ok_or("D3D11CreateDevice gave no context")?;
    // SAFETY: the device belongs to the output's adapter.
    let dup = unsafe { output.DuplicateOutput(&device) }.map_err(err("DuplicateOutput"))?;
    Ok(PrimaryDuplication {
        device,
        context,
        output,
        dup,
        size,
    })
}

/// Creates a single-mip, single-sample `DXGI_FORMAT_B8G8R8A8_UNORM` texture on `device`.
pub(crate) fn create_texture(
    device: &ID3D11Device,
    size: Size,
    usage: D3D11_USAGE,
    bind: u32,
    cpu: u32,
) -> Result<ID3D11Texture2D, String> {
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
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: `desc` is complete; the out pointer is a live local.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(err("CreateTexture2D"))?;
    texture.ok_or_else(|| "CreateTexture2D gave no texture".to_owned())
}

/// Creates a CPU-readable BGRA staging texture of `size` on `device`.
pub(crate) fn create_staging_texture(
    device: &ID3D11Device,
    size: Size,
) -> Result<ID3D11Texture2D, String> {
    create_texture(
        device,
        size,
        D3D11_USAGE_STAGING,
        0,
        D3D11_CPU_ACCESS_READ.0 as u32,
    )
}

impl Duplication {
    /// Starts duplicating the primary monitor.
    pub fn primary() -> Result<Duplication, String> {
        let p = open_primary(D3D11_CREATE_DEVICE_FLAG(0))?;
        let staging = create_staging_texture(&p.device, Size { w: 1, h: 1 })?;
        Ok(Duplication {
            device: p.device,
            context: p.context,
            output: p.output,
            dup: p.dup,
            staging,
            fixed_probe: false,
        })
    }

    /// One fixed, upright coordinate system for a series of pixel timings.
    /// Abort on a display change rather than carrying a stale probe into a new session.
    pub fn fixed_primary_probe() -> Result<Self, String> {
        let mut probe = Self::primary()?;
        // SAFETY: a plain getter on the newly created session.
        let rotation = unsafe { probe.dup.GetDesc() }.Rotation;
        if rotation != DXGI_MODE_ROTATION_IDENTITY && rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
            return Err("picker benchmark needs an unrotated primary display".to_owned());
        }
        probe.fixed_probe = true;
        Ok(probe)
    }

    /// Drops the frames waiting now.
    pub fn drain(&mut self) {
        while let Ok(Some(_)) = self.next(0, 0, 0) {}
    }

    /// Waits up to `timeout_ms` for a new frame, and returns its present time (a
    /// QueryPerformanceCounter value) and its pixel at `x`, `y` of the monitor, BGRA.
    /// `Ok(None)` when no new picture came. The duplication is made again if Windows took
    /// it away (a mode change, the secure desktop).
    pub fn next(
        &mut self,
        timeout_ms: u32,
        x: u32,
        y: u32,
    ) -> Result<Option<(i64, [u8; 4])>, String> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // SAFETY: both out pointers are live locals.
        match unsafe {
            self.dup
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST && !self.fixed_probe => {
                // SAFETY: the device belongs to the output's adapter.
                self.dup = unsafe { self.output.DuplicateOutput(&self.device) }
                    .map_err(err("DuplicateOutput again"))?;
                return Ok(None);
            }
            Err(e) => return Err(format!("AcquireNextFrame: {e}")),
        }
        let pixel = self.read(resource, x, y);
        // SAFETY: a frame was acquired above.
        let _ = unsafe { self.dup.ReleaseFrame() };
        let pixel = pixel?;
        // A frame with only a pointer move has no present time: no new picture.
        Ok((info.LastPresentTime != 0).then_some((info.LastPresentTime, pixel)))
    }

    fn read(&self, resource: Option<IDXGIResource>, x: u32, y: u32) -> Result<[u8; 4], String> {
        let texture: ID3D11Texture2D = resource
            .ok_or("no desktop picture")?
            .cast()
            .map_err(err("desktop picture"))?;
        let area = D3D11_BOX {
            left: x,
            top: y,
            front: 0,
            right: x + 1,
            bottom: y + 1,
            back: 1,
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: both textures are on this device; the box lies inside the monitor (the
        // caller gives monitor coordinates); `mapped` is a live local and is read only while
        // the staging texture is mapped.
        unsafe {
            self.context
                .CopySubresourceRegion(&self.staging, 0, 0, 0, 0, &texture, 0, Some(&area));
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(err("Map"))?;
            let px = std::ptr::read(mapped.pData.cast::<[u8; 4]>());
            self.context.Unmap(&self.staging, 0);
            Ok(px)
        }
    }
}

fn find_primary(
    factory: &IDXGIFactory1,
) -> Result<(IDXGIAdapter1, IDXGIOutput1, (u32, u32)), String> {
    for a in 0.. {
        // SAFETY: plain enumeration; it ends with an error.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(a) }) else {
            break;
        };
        for o in 0.. {
            // SAFETY: as above.
            let Ok(output) = (unsafe { adapter.EnumOutputs(o) }) else {
                break;
            };
            // SAFETY: plain getter.
            let Ok(desc) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            let r = desc.DesktopCoordinates;
            if r.left == 0 && r.top == 0 {
                let output = output.cast::<IDXGIOutput1>().map_err(err("IDXGIOutput1"))?;
                let size = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
                return Ok((adapter, output, size));
            }
        }
    }
    Err("no output at 0,0".to_owned())
}
