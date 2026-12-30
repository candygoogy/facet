//! `facet-video.exe`, Facet's video helper: it records the screen and
//! plays clips in the clip window. Core starts it (`facet-video.exe record`, or `clip <path>`)
//! and talks to it over its own pipe, `snip_ipc::video_pipe_name` of Core's; the helper
//! tells Core every change of the recording's state over Core's pipe. A crash here never
//! takes Core down: Core watches the process and shows a message.
//!
//! The recording's state machine ([`session`]) is pure; the rest calls Windows.

pub mod bar_swap;
pub mod border;
pub mod clip_window;
pub mod control_bar;
pub mod countdown;
pub mod cue;
pub mod follow;
pub mod game_hud;
pub mod gif_panel;
pub mod helper;
pub mod layer;
pub mod link;
pub mod session;
#[cfg(test)]
mod test_dir;

use snip_win::transfer_file::identity as clip_file;

pub use helper::{Launch, USAGE, parse_args, parse_command, run};
