//! The window kit every program of snip builds its windows from, so Core's and the video
//! helper's windows match (one design per kind of thing): the transient windows with
//! Windows' material and their motion ([`transient`]), the top-centre toast ([`Toast`]),
//! and the normal window with Windows' caption buttons and Mica behind it
//! ([`register_frame_class`], [`mica_or_solid`]).

mod mica_frame;
mod toast_host;
pub mod transient;

pub use mica_frame::{
    MICA_BASE_DARK, MICA_BASE_LIGHT, frame_client_size, frame_outer_for, frame_paints_base,
    frame_scale, mica_base, mica_or_solid, register_frame_class,
};
pub use toast_host::{
    HOLD, MAX_FRAME_DEFERS, ShowSteps, StagedToast, Toast, hold_wait_ms, should_paint_frame,
};
