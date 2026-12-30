//! Drawings on a capture: the objects, the document that holds them with its undo history,
//! and the tools that turn pointer input into objects. Pure: no Windows calls; `snip-render`
//! paints what this crate describes.

#![forbid(unsafe_code)]

mod arrow;
mod caption;
pub use caption::{Alignment, CAPTION_FONTS, LetterStyle};
mod document;
pub mod frame;
mod history;
mod hit;
mod ink;
mod object;
mod palette;
mod rotate;
pub mod spotlight;
mod tools;

pub use arrow::{arrow_head, constrain, head_half_width, head_length};
pub use document::{Document, PictureChange};
pub use hit::{bounds, covered_reach, distance_to_segment, hit_test};
pub use ink::{Ink, solid_line};
pub use object::{
    BLUR_DEFAULT_STRENGTH, BLUR_STRENGTHS, Blur, BlurLook, Color, INK_CHUNK, InkPoints, Object,
    ObjectId, Redaction, Shape, ShapeKind, Stroke, TextBox, TextFeedback, blur_block,
    blur_block_sigma, blur_feather, blur_margin_blocks, blur_reach, blur_sigma, ink_hash,
    pixel_block,
};
pub use palette::{HIGHLIGHTER_ALPHA, NamedColor, PALETTE, TRANSPARENT, default_style};
pub use rotate::{
    ROTATION_HANDLE_DIP, ROTATION_HANDLE_REACH_DIP, ROTATION_SNAP, rotate_about, rotation_handle,
};
pub use tools::{
    BlurStyle, BlurToolLook, CHANGED_PARTS, Effect, HIT_TOLERANCE, Input, KeyEdit,
    MIN_POINT_DISTANCE, MIN_SHAPE_DRAG, Mods, Style, Tool, ToolState,
};
