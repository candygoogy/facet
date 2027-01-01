//! snip-ocr's integration tests, one module per subject, in one test binary so an
//! OCR change links it once.

#![expect(
    clippy::unwrap_used,
    reason = "the helpers must render a valid code or text sample before recognition"
)]

mod qr;
mod recognise;
