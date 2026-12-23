//! snip-core's integration tests, one module per subject, in one test binary so a
//! core change links it once. `crash.rs` stays a binary of its own: it needs the
//! `crash-test` feature.

mod app;
mod cleanup;
mod command_props;
mod editor;
mod icon;
mod imports;
mod long_run;
mod overlay;
mod pin;
mod settings_apply;
