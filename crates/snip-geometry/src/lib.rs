//! Rectangles, bitmaps, monitor layout and the selection state machines. Pure: no Windows calls.

#![forbid(unsafe_code)]

mod bitmap;
pub mod design;
pub mod frame;
mod freeform;
mod layout;
pub mod magnetic;
mod pin;
mod rect;
mod selection;
pub mod video;
mod zones;

pub use bitmap::Bitmap;
pub use freeform::{ClosedPath, FreeformPath};
pub use layout::{Layout, LayoutError, Monitor, MonitorId};
pub use magnetic::{
    NUDGE_RELEASE_DIP, SAMPLE_LEN_DIP, SLOW_SPEED_DIP_PER_S, SNAP_REACH_DIP, SnapAxes, SnapGate,
    SnapResult, StartSnapResult, luma_bgra, snap_edges_on, snap_start_point,
};
pub use pin::{
    PIN_DETENT_UNITS, PIN_GRAB_DIP, PIN_MAX_ZOOM, PIN_MIN_OPACITY, PIN_MIN_SIDE_DIP,
    PIN_MIN_VISIBLE_DIP, PIN_MIN_ZOOM, PIN_OPACITY_STEP, PIN_WHEEL_NOTCH, PIN_ZOOM_STEP,
    pin_clamp_drag, pin_clipped, pin_keep_on_screen, pin_max_zoom, pin_min_zoom, pin_opacity_wheel,
    pin_size, pin_windows, pin_zoom_around, pin_zoom_step, pin_zoom_wheel,
};
pub use rect::{Point, PointF, Rect, RectF, Size, add_part, dip_to_px};
pub use selection::{
    Handle, MIN_DRAG_PX, Mode, Outcome, Pointer, Region, SelKey, Selection, WindowInfo, handle_at,
};
pub use zones::{
    BAR_LEVEL_SIDE_DIP, DEFAULT_LEVEL_AREA_DIP2, DEFAULT_LEVEL_SIDE_DIP, ITEM_GROUP, LAYOUT_GROUP,
    MIN_LEVEL_SIDE_DIP, MIN_ZONE_AREA_PX, MIN_ZONE_SIDE_PX, NEAR_LEVEL_DIP, NEAR_LEVEL_PERCENT,
    NEAR_RECT_PX, OccludeScratch, RawPart, Zone, ZoneKind, ZoneLevel, ZoneScale, ZoneTree,
    clip_parts_to_ancestors, is_group, occlude_rect_at, occlude_rects, zone_large_enough,
};

/// Formats `n` with ASCII thousands separators (`30,000`).
pub fn format_commas(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod fixtures {
    use super::{Point, Rect};

    pub(super) fn point(x: i32, y: i32) -> Point {
        Point { x, y }
    }

    pub(super) fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }
}
