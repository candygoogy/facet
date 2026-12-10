//! Rectangles, bitmaps, monitor layout and the selection state machines. Pure: no Windows calls.

#![forbid(unsafe_code)]

mod bitmap;
pub mod design;
mod freeform;
mod layout;
pub mod magnetic;
mod rect;
mod selection;
pub mod video;
mod zones;

pub use bitmap::Bitmap;
pub use freeform::{ClosedPath, FreeformPath};
pub use layout::{Layout, LayoutError, Monitor, MonitorId};
pub use magnetic::{
    NUDGE_RELEASE_DIP, SAMPLE_LEN_DIP, SLOW_SPEED_DIP_PER_S, SNAP_REACH_DIP, SnapGate, SnapResult,
    StartSnapResult, luma_bgra, snap_corner, snap_edges, snap_start_point,
};
pub use rect::{Point, PointF, Rect, RectF, Size, add_part, dip_to_px};
pub use selection::{
    Handle, MIN_DRAG_PX, Mode, Outcome, Pointer, Region, SelKey, Selection, WindowInfo,
};
pub use zones::{Zone, ZoneKind, ZoneLevel, ZoneTree};
