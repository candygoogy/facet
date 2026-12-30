//! The messages snip's two programs send each other over the named pipe, their framing, and
//! the pipe itself ([`Server`], [`send`]).
//!
//! Everything read from the pipe is untrusted: decoding never panics, and anything that is
//! not exactly one known message is an [`IpcError`] for the caller to drop.

mod frame;
mod message;
mod pipe;
mod published;
pub mod video;

/// Fixed refusal codes for [`Request::PrepareUpdate`]. Other refusals are errors.
pub mod update {
    pub use crate::message::{counter, update_remaining as remaining};
    /// Recording, including countdown and finalisation.
    pub const RECORDING: &str = "recording";
    /// There are unsaved editor changes.
    pub const UNSAVED: &str = "unsaved";
}

pub use frame::{
    CoreProtocol, IpcError, MAX_FRAME, Protocol, VideoProtocol, decode_reply, decode_request,
    encode_reply, encode_request, read_frame,
};
pub use message::{
    Always, AudioChanges, AudioChoice, OpenFailure, OpenWithState, RecordingAudio, Reply, Request,
};
pub use pipe::{
    Client, MAX_CONNECTIONS, REQUEST_TIME, Server, data_dir_instance, own_session_and_user,
    pipe_name, send, send_as, send_as_if, send_as_with, send_command, send_with, session_pipe_name,
    ui_instance,
};
pub use video::{
    ALREADY_RUNNING, HELPER_DATA_ARG, HELPER_FORWARDED_EXIT, HELPER_SETTINGS_ARG, JobError,
    MicState, PixelRect, RecState, RecordJob, StopReason, TEMPORARY_RECORDINGS, Target, VideoReply,
    VideoRequest, clip_name_is_free, clip_names_may_match, clip_path_allowed, is_temporary_clip,
    temporary_recordings_folder, validate, video_pipe_name,
};
