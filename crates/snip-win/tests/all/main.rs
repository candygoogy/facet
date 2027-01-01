//! snip-win's integration tests, one module per subject, in one test binary so a
//! win change links it once.

#![expect(
    clippy::unwrap_used,
    reason = "the helpers require a fresh instance or a writable test journal"
)]

mod instance;
mod journal;
mod journal_contract;
mod journal_props;
mod keys;
mod system;
