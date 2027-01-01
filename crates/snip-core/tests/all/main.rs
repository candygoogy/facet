//! snip-core's integration tests, one module per subject, in one test binary so a
//! core change links it once. `crash.rs` stays a binary of its own: it needs the
//! `crash-test` feature.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "the app helpers must set up an isolated copy and its test files"
)]

mod app;
mod cleanup;
mod command_props;
mod editor;
mod icon;
mod imports;
mod overlay;
mod pin;
mod settings_apply;
