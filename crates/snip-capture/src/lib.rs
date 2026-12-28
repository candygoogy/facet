//! Freezing the screen, window snapshots and reading regions back.
//!
//! [`freeze`] copies every monitor into textures on the renderer's Direct3D device, so the
//! overlay draws them straight away. [`start_read`] and [`Readback::poll`] read a selection
//! back to the CPU in normal colours without waiting for the graphics card; [`read_region`]
//! waits. Every unsafe block states why it is sound.
//!
//! The device's immediate context is not thread-safe: call [`freeze`], [`start_read`],
//! [`Readback::poll`] and [`read_region`] on the thread that renders with that device. Only
//! the worker that fetches pointer-free pictures uses it from another thread, and only
//! on a device whose context is protected for that.

mod bands;
mod clean;
mod freeze;
mod hdr;
mod hdr_gpu;
mod panels;
mod patch;
mod read;
mod staging;
mod uia;
mod warm;
mod windows;
mod zone_progress;
mod zones;
pub use zone_progress::{WindowProgress, ZoneReport};

pub use clean::forget_monitors;
pub use freeze::{
    CleanPicture, DuplicationPointer, FreezeNote, FreezeOptions, FreezeTiming, Frozen, freeze,
    freeze_quick, freeze_quick_with_defer, freeze_with, ms, release_kept_staging,
    release_replaced_device, release_staging_of, sdr_white_level, trim_idle, warm_hdr,
};
pub use hdr::scrgb_to_srgb8;
pub use patch::CleanFit;
pub use read::{
    LumaGrid, LumaReadback, Picture, Readback, Tap, is_all_black, read_region, start_luma_read,
    start_read, start_read_without_pointer,
};
#[cfg(feature = "test-support")]
pub use staging::kept_on as kept_staging;
pub use warm::{SparePictures, WarmDuplication};
pub use windows::{
    Hug, Hugged, title_of, window_rects_snapshot, window_snapshot, window_snapshot_quick,
};
pub use zones::{Wake, ZoneSource, child_zones};

/// Why a capture failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CaptureError {
    /// A monitor of the layout is not there any more: the display layout changed. Rebuild the
    /// layout and try again.
    #[error("a monitor of the layout is gone")]
    NoDisplay,
    /// Windows took the screen away, as on the lock screen, the secure desktop or during a
    /// mode change.
    #[error("access to the screen was lost")]
    AccessLost,
    /// No allowed capture method works for a monitor, or the request cannot be served.
    #[error("no capture method is available")]
    Unsupported,
    /// A clean version of the requested pixels is still being fetched.
    #[error("waiting for the pixels under the pointer")]
    PointerPending,
    /// Windows drew a pointer into this area and its background could not be recovered.
    #[error("the pixels under the pointer are unavailable")]
    PointerUnavailable,
    /// Another Windows failure.
    #[error(transparent)]
    Win(#[from] snip_win::WinError),
}

/// A way of capturing a monitor, in the order [`freeze`] tries them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Method {
    /// Desktop Duplication. Fastest; only for monitors driven by the device's own adapter.
    Duplication,
    /// Windows Graphics Capture.
    GraphicsCapture,
    /// The classic GDI screen copy.
    ScreenCopy,
}

impl Method {
    /// Every method, in the order [`freeze`] tries them.
    pub const ALL: [Method; 3] = [
        Method::Duplication,
        Method::GraphicsCapture,
        Method::ScreenCopy,
    ];
}

#[cfg(test)]
mod fixtures {
    use snip_geometry::Rect;

    pub(super) const fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }
}
