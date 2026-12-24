//! Frames for the scrolling capture: the monitor capture Facet already has ([`freeze`]),
//! read back for one rectangle. Windows left out of captures (Facet's own bar and border,
//! and any window that asks for it) stay out, and the pointer is not in the picture.
//!
//! The frames are taken on a Direct3D device of their own, made on the graphics card the
//! renderer uses. [`freeze`] must run on the thread that uses its device's context: on an
//! HDR monitor it converts the frame there and swaps the context's state while it does.
//! The run's thread is not the renderer's, and the renderer's lock does not cover what
//! Direct2D draws between two of its own calls, so on the renderer's device a frame could
//! disturb a bar, border or editor that is being drawn. With a device nobody else uses
//! there is nothing to disturb, and no frame has to wait for the thread that draws.

use snip_geometry::{Bitmap, Layout, Monitor, Rect, Region};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::Interface;

use crate::{CaptureError, freeze, read_region};

/// Takes pictures of one rectangle of one monitor.
pub struct MonitorFrames {
    device: ID3D11Device,
    layout: Layout,
    crop: Rect,
}

impl MonitorFrames {
    /// Frames of `crop` (physical pixels on the virtual desktop), which must lie on
    /// `monitor`, taken on a device of their own on the graphics card of `like` (the
    /// renderer's device). Call it, and [`MonitorFrames::frame`], on the one thread that
    /// takes the frames. `None` when the rectangle is empty or not on the monitor, or no
    /// device could be made.
    pub fn new(like: &ID3D11Device, monitor: Monitor, crop: Rect) -> Option<MonitorFrames> {
        if crop.is_empty() || monitor.bounds.intersect(&crop) != Some(crop) {
            return None;
        }
        let layout = Layout::new(vec![monitor]).ok()?;
        Some(MonitorFrames {
            device: own_device(like)?,
            layout,
            crop,
        })
    }

    /// The rectangle the frames show.
    pub fn crop(&self) -> Rect {
        self.crop
    }

    /// The rectangle as it is on screen now: opaque pixels, four bytes each, row after row
    /// without padding.
    pub fn frame(&mut self) -> Result<Bitmap, CaptureError> {
        let frozen = freeze(&self.device, &self.layout)?;
        read_region(&frozen, &Region::Rect(self.crop))
    }
}

/// A device of its own on the graphics card `like` is on, with BGRA support as captures
/// need. With an adapter given, the driver type must be "unknown".
fn own_device(like: &ID3D11Device) -> Option<ID3D11Device> {
    // SAFETY: plain COM calls on a live device.
    let adapter = unsafe { like.cast::<IDXGIDevice>().ok()?.GetAdapter() }.ok()?;
    let mut device = None;
    // SAFETY: the adapter is live and the out pointer is a live local.
    unsafe {
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
    }
    .ok()?;
    device
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;

    /// The session's frames never share a device with the renderer: the device made for
    /// them is another one, on the same graphics card.
    #[test]
    fn the_frames_get_a_device_of_their_own_on_the_same_card() {
        let mut renderers = None;
        // SAFETY: plain device creation; the out pointer is a live local.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut renderers),
                None,
                None,
            )
        }
        .expect("a software device");
        let renderers = renderers.expect("a device");
        let own = own_device(&renderers).expect("a device of its own");
        assert_ne!(own.as_raw(), renderers.as_raw());
        let card = |d: &ID3D11Device| {
            // SAFETY: plain COM calls on a live device.
            unsafe {
                d.cast::<IDXGIDevice>()
                    .and_then(|x| x.GetAdapter())
                    .and_then(|a| a.GetDesc())
            }
            .map(|desc| (desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart))
            .expect("the device's card")
        };
        assert_eq!(card(&own), card(&renderers));
    }
}
