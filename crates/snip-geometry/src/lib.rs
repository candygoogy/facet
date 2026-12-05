//! Rectangles, bitmaps, monitor layout and the selection state machines. Pure: no Windows calls.

#![forbid(unsafe_code)]

mod bitmap;
pub mod design;
mod freeform;
mod layout;
mod rect;
mod selection;
pub mod video;

pub use bitmap::Bitmap;
pub use freeform::{ClosedPath, FreeformPath};
pub use layout::{Layout, LayoutError, Monitor, MonitorId};
pub use rect::{Point, PointF, Rect, RectF, Size, add_part, dip_to_px};
pub use selection::{
    Handle, MIN_DRAG_PX, Mode, Outcome, Pointer, Region, SelKey, Selection, WindowInfo,
};
