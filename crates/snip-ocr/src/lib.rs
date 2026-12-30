//! Offline text recognition with PP-OCRv6 for selections and Windows for
//! large pictures, unsupported scripts and model failures.
//!
//! A host that dispatches [`worker_main`] at startup can use the bundled
//! models. Other hosts use the Windows path. [`recognise`] reads the words
//! of a picture, cutting it into overlapping tiles on Windows when it is
//! larger than the recogniser takes ([`plan_tiles`], [`merge_tiles`]) and scaling it up
//! when it is smaller, each tile inside a margin matched to its edge, as the recogniser drops
//! text touching the edge; a large picture is cut into horizontal bands that several threads
//! recognise at once. It blocks, so the app calls it through [`submit`], which runs it on
//! a thread of its own, started on first use. [`read_qr`] reads QR codes, beside the words
//! when a [`Job`] asks for them. Nothing here touches a window.

mod bands;
mod margin;
mod model;
mod pool;
mod qr;
mod recognise;
mod thread;
mod tiles;
mod worker;

pub use qr::read_qr;
#[cfg(feature = "manual-benches")]
pub use recognise::recognise_in_bands;
pub use recognise::{OcrError, error_message, languages, recognise};
#[cfg(feature = "test-support")]
pub use thread::calls;
pub use thread::{Deliver, Done, Job, prepare, submit, submit_opaque};
pub use tiles::{Tile, merge_tiles, plan_tiles};
pub use worker::worker_main;

/// A QR code found in a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrHit {
    /// What the code says.
    pub text: String,
    /// Where the code sits, in the picture's pixels.
    pub rect: snip_geometry::Rect,
}
