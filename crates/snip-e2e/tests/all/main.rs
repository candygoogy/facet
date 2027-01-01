//! snip-e2e's integration tests, one module per subject, in one test binary so an
//! e2e change links it once.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "the hidden desktop tests require a successful report with stable clipboard state"
)]

mod hidden;
mod home_new;
mod video_pattern;
