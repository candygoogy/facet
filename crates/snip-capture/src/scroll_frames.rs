//! Frames for the scrolling capture: the monitor capture Facet already has ([`freeze`]),
//! read back for one rectangle. Windows left out of captures (Facet's own bar and border,
//! and any window that asks for it) stay out, and the pointer is not in the picture.

use snip_geometry::{Bitmap, Layout, Monitor, Rect, Region};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;

use crate::{CaptureError, freeze, read_region};

/// Takes pictures of one rectangle of one monitor.
pub struct MonitorFrames {
    device: ID3D11Device,
    layout: Layout,
    crop: Rect,
}

impl MonitorFrames {
    /// Frames of `crop` (physical pixels on the virtual desktop), which must lie on
    /// `monitor`. `device` is a hardware device with BGRA support whose immediate context
    /// is protected for use from more than one thread, as the renderer's is. `None` when
    /// the rectangle is empty or not on the monitor.
    pub fn new(device: ID3D11Device, monitor: Monitor, crop: Rect) -> Option<MonitorFrames> {
        if crop.is_empty() || monitor.bounds.intersect(&crop) != Some(crop) {
            return None;
        }
        let layout = Layout::new(vec![monitor]).ok()?;
        Some(MonitorFrames {
            device,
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
