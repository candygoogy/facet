//! snip-ui's integration tests, one module per subject, in one test binary so a
//! UI change links it once.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a missing control or failed window setup must fail the calling test"
)]

mod common;
mod first_run;
mod frames;
mod home;
mod main_window;
mod open_picture;
mod settings;
mod start;
mod updates;
