//! snip-capture's integration tests, one module per subject, in one test binary so a
//! capture change links it once.

#![expect(
    clippy::unwrap_used,
    reason = "the capture helpers need a working device and a complete frame"
)]

mod freeze;
#[cfg(feature = "test-support")]
mod measure;
#[cfg(feature = "test-support")]
mod readback;
