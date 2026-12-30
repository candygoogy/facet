//! Clipboard, PNG and JPEG encoding, file names and saving.

pub mod clipboard;
mod com;
pub mod drag;
pub mod encode;
pub mod names;
pub mod open;
mod png_parallel;
pub mod save;

pub use clipboard::{
    ClipError, ClipPng, ClipTicket, DibBlock, PictureReceiver, PictureSender, PlaceSteps,
    clipboard_files, clipboard_number, copy_dib_then, copy_dib_timed, copy_file_then, copy_files,
    copy_files_asked, copy_image, copy_image_then, copy_image_timed, copy_rows_timed, copy_text,
    flush_clipboard, flush_clipboard_within, paste_image, picture_channel, read_files, read_image,
    read_text, start_clipboard_thread,
};
pub use drag::{drag_out, drag_thumbnail};
pub use encode::{encode_jpg, encode_png};
pub use names::{Kind, LocalTime, file_name, unique_path};
pub use open::{
    MAX_OPEN_BYTES, MAX_OPEN_SIDE, OpenError, PictureKind, open_picture, open_picture_bytes,
    openable_size, supported_extension,
};
pub use save::{
    SaveOutcome, SaveStage, UniqueFile, auto_save, encode_for_file, format_of, save_as_dialog,
    save_as_dialog_in, save_encoded, save_encoded_replacing, save_gif_dialog, save_trim_dialog,
    save_video_dialog, sweep_leftovers, write_unique, write_unique_tracked,
};
