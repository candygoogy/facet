//! What every video helper shares: timeline maths, the test pattern's marks, the
//! graphics device, sound (system sound and microphone capture, mixing) and the clip
//! player. `timeline` and `marks` are pure and contain no unsafe code.

#![deny(unsafe_code)]

pub mod audio;
mod clip_worker;
mod convert;
mod deferred;
mod device;
mod encoder;
mod finish;
mod gif_export;
mod gif_palette;
mod keyframes;
pub mod marks;
mod media_file;
mod mp4box;
mod player;
mod recorder;
mod remux;
mod source;
/// Where the test programs are (for desktop tests; not part of the product).
#[doc(hidden)]
pub mod test_programs;
pub mod timeline;
mod trim;
mod verify;

pub use convert::hdr_to_sdr;
pub use device::{
    GraphicsDevice, MediaDevice, MediaError, SourceFrame, give_back_idle_media_memory,
    media_device, warm_encoder, warm_encoder_for,
};
pub use encoder::{
    AUDIO_CHANNELS, AUDIO_RATE, EncoderKind, FRAME_TIMING, FrameTiming, VideoWriter,
    release_warm_encoder,
};
#[doc(hidden)]
pub use finish::{FinishStep, TableSample, TableTrack, finish_in_place_until, plain_tables};
pub use gif_export::{
    GifOptions, GifSizes, estimate_gif_bytes, estimate_gif_sizes, export_gif, export_gif_to,
    release_gif_device, strip_thumbnails,
};
pub use player::{Player, PlayerSnapshot};
pub use recorder::{Armed, MIN_FREE_BYTES, Recorder, RecorderHooks, Summary, THUMBNAIL_MAX};
pub use remux::{
    Destination, move_new, remux_by_copy, remux_to_plain, remux_unless, reserve_temporary,
};
pub use source::{Source, SourceEvent, expected_video_size};
pub use timeline::*;
pub use trim::{TrimRoute, trim, trim_by, trim_cancellable, trimmed_name};
pub use verify::{
    ClipReport, CodedFrame, FrameMarks, clip_is_fragmented, coded_frames, counter_at, inspect,
    seek_landing, texture_counter, write_pattern_clip,
};
