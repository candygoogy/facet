//! snip-ipc's integration tests, one module per subject, in one test binary so an
//! IPC change links it once.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "the pipe helpers must connect and exchange complete frames"
)]

mod contract;
mod frame_props;
mod pipe;
mod video;
