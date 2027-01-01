//! High-contrast and theme rendering checks for Frame and Spotlight flyouts.
//! Isolated test binary because `snip_render::contrast::set` is process-wide.

use snip_draw::{Tool, default_style};
use snip_geometry::{Bitmap, Rect, Size, dip_to_px};
use snip_render::contrast::{self, DESERT, NIGHT_SKY};
use snip_render::{
    Backend, ControlId, FlyoutKind, FramePanel, Motion, RecordAction, Renderer, SpotPanel,
    TextTools, ToolbarKind, command_row, flyout, markup_toolbar, paint_flyout,
};
