//! snip-render's integration tests, one module per subject, in one test binary so a
//! renderer change links it once. Reference pictures stay in `tests/pictures/`.
//! `contrast.rs` stays a binary of its own: it sets the process-wide contrast theme.

#![expect(
    clippy::unwrap_used,
    reason = "the picture helpers must draw and read back a complete frame"
)]

mod clip_controls;
mod color_picker;
mod common;
mod controls;
mod draw;
mod editor_controls;
mod flatten;
mod frame_spotlight_cases;
mod lens;
mod markup_controls;
#[cfg(feature = "manual-benches")]
mod measure_after_capture;
mod obscure;
mod overlay;
mod parts;
mod preview;
mod recording;
mod renderer;
mod rotation;
mod tall;
mod text_controls;
mod toast;
mod tray_menu;
