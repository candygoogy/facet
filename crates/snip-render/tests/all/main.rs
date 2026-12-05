//! snip-render's integration tests, one module per subject, in one test binary so a
//! renderer change links it once. Reference pictures stay in `tests/pictures/`. `draw.rs`
//! stays a binary of its own: its timing test must not share the processor with these.

mod clip_controls;
mod color_picker;
mod common;
mod controls;
mod editor_controls;
mod flatten;
mod lens;
mod markup_controls;
mod obscure;
mod overlay;
mod parts;
mod preview;
mod recording;
mod renderer;
mod rotation;
mod text_controls;
mod text_layer;
mod toast;
mod tray_menu;
