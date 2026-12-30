//! snip-render's integration tests, one module per subject, in one test binary so a
//! renderer change links it once. Reference pictures stay in `tests/pictures/`.
//! `contrast.rs` stays a binary of its own: it sets the process-wide contrast theme.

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
#[cfg(feature = "manual-benches")]
mod measure_obscure;
#[cfg(feature = "manual-benches")]
mod measure_ordinary;
#[cfg(feature = "manual-benches")]
mod measure_tall;
mod obscure;
mod overlay;
mod parts;
mod preview;
mod recording;
mod renderer;
mod rotation;
mod tall;
mod text_controls;
#[cfg(feature = "manual-benches")]
mod text_layer;
mod toast;
mod tray_menu;
