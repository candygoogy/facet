//! snip-media's integration tests, one module per subject, in one test binary so a
//! media change links it once.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "the helpers must produce usable test clips and find the pattern window"
)]

mod audio;
mod clips;
mod convert;
mod encoder;
mod finish;
mod gif;
mod measure;
mod pattern_program;
mod player;
mod recorder;
mod source;
mod timeline_props;
mod trim;

// Under cargo test the three modules that launch pattern.exe share a process.
static DESKTOP: std::sync::Mutex<()> = std::sync::Mutex::new(());
