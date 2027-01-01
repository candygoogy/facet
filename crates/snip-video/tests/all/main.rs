//! snip-video's integration tests, one module per subject, in one test binary so a
//! video change links it once.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "the recording helpers require working test files, devices and child processes"
)]

mod clip;
mod helper;
mod imports;
mod record_bar_blend;
mod session;
