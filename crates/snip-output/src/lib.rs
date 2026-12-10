//! Clipboard, PNG and JPEG encoding, file names and saving.

pub mod clipboard;
mod com;
pub mod drag;
pub mod encode;
pub mod names;
pub mod save;

pub use clipboard::{
    ClipError, copy_files, copy_image, copy_image_then, copy_text, flush_clipboard, paste_image,
    read_files, read_image, read_text,
};
pub use drag::{drag_out, drag_thumbnail};
pub use encode::{encode_jpg, encode_png};
pub use names::{Kind, LocalTime, file_name, unique_path};
pub use save::{
    SaveOutcome, auto_save, format_of, save_as_dialog, save_as_dialog_in, save_gif_dialog,
    save_video_dialog,
};
