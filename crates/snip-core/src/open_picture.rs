//! Opening an existing picture file or clipboard picture in Core's editor.
//!
//! Kept in its own module so Core's `app.rs` stays clean while other jobs edit it.

use std::path::Path;
use std::sync::Arc;

use snip_geometry::Bitmap;
use snip_ipc::OpenFailure;
use snip_output::OpenError;
use snip_output::clipboard::{PasteFailure, paste_result};
use tracing::{info, warn};

/// Whether `path` is a Windows UNC network path (`\\server\share`, `//server/share`,
/// `\\?\UNC\...`, `\\.\UNC\...`). Used to refuse network fetches on paste.
pub(crate) fn is_unc_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix(r"\\.\")) {
        return rest
            .get(..4)
            .is_some_and(|head| head.eq_ignore_ascii_case(r"UNC\"));
    }
    s.starts_with(r"\\") || s.starts_with("//")
}

/// Maps `snip_output::OpenError` into the IPC `OpenFailure` sent back to Home or the CLI.
pub(crate) fn map_open_error(error: OpenError) -> OpenFailure {
    match error {
        OpenError::UnsupportedKind => OpenFailure::UnsupportedKind,
        OpenError::MissingWebpCodec => OpenFailure::MissingWebpCodec,
        OpenError::Broken => OpenFailure::Broken,
        OpenError::TooLarge { width, height } => OpenFailure::TooLarge { width, height },
    }
}

/// Reads and decodes `path` off Core's UI thread.
pub(crate) fn read_picture_file(path: &Path) -> Result<Arc<Bitmap>, OpenFailure> {
    let started = std::time::Instant::now();
    match snip_output::open_picture(path) {
        Ok(bitmap) => {
            info!(
                w = bitmap.size.w,
                h = bitmap.size.h,
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "open: picture decoded"
            );
            Ok(Arc::new(bitmap))
        }
        Err(err) => {
            warn!(
                ?err,
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "open: picture refused"
            );
            Err(map_open_error(err))
        }
    }
}

/// Reads and decodes a picture from the clipboard off Core's UI thread.
///
/// Reads only image data (`PNG`, `CF_DIBV5`, `CF_DIB`) or a single local picture file
/// copied in Explorer (`CF_HDROP`, never a UNC network path). Never reads `CF_UNICODETEXT`,
/// so pasted URLs or UNC paths never cause any network access.
pub(crate) fn read_clipboard_picture() -> Result<Arc<Bitmap>, OpenFailure> {
    let started = std::time::Instant::now();
    match paste_result() {
        Ok((bitmap, format)) => {
            info!(
                format,
                w = bitmap.size.w,
                h = bitmap.size.h,
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "open: clipboard picture decoded"
            );
            return Ok(Arc::new(bitmap));
        }
        Err(PasteFailure::Invalid) => {
            warn!(
                ms = started.elapsed().as_secs_f64() * 1000.0,
                "open: clipboard picture could not be decoded"
            );
            return Err(OpenFailure::Broken);
        }
        Err(PasteFailure::Empty | PasteFailure::Busy | PasteFailure::Read) => {}
    }
    if let Some(files) = snip_output::clipboard_files()
        && files.len() == 1
        && !is_unc_path(&files[0])
        && snip_output::supported_extension(&files[0])
    {
        return read_picture_file(&files[0]);
    }
    info!(
        ms = started.elapsed().as_secs_f64() * 1000.0,
        "open: no picture on the clipboard"
    );
    Err(OpenFailure::NoClipboardPicture)
}

/// Formats `n` with commas (e.g. `30,000`).
pub(crate) fn format_commas(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Console message for `facet open <file>` when Core reports `OpenFailure`.
pub fn cli_error_message(path: &Path, error: &OpenFailure) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    match error {
        OpenFailure::UnsupportedKind => {
            format!("Facet can't open {name}. It opens PNG, JPG, BMP and WebP pictures.")
        }
        OpenFailure::MissingWebpCodec => {
            format!("Facet can't open {name}. WebP pictures need Windows' WebP Image Extension.")
        }
        OpenFailure::Broken => {
            format!("Couldn't open {name}. The file is damaged or isn't a picture.")
        }
        OpenFailure::TooLarge { width, height } => format!(
            "{name} is too large to open. It is {} x {} pixels. Make it smaller, then try again.",
            format_commas(*width),
            format_commas(*height),
        ),
        OpenFailure::NoClipboardPicture => "There's no picture on the clipboard.".to_owned(),
    }
}

/// Short toast line shown when `facet open <file>` started Core cold and opening failed.
pub(crate) fn open_error_toast(error: &OpenFailure) -> &'static str {
    match error {
        OpenFailure::UnsupportedKind => "Facet can\u{2019}t open this kind of file",
        OpenFailure::MissingWebpCodec => "WebP pictures need Windows\u{2019} WebP Image Extension",
        OpenFailure::Broken => "The file is damaged or isn\u{2019}t a picture",
        OpenFailure::TooLarge { .. } => "That picture is too large to open",
        OpenFailure::NoClipboardPicture => "There\u{2019}s no picture on the clipboard",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_unc_paths_and_allows_local_paths() {
        for unc in [
            r"\\server\share\pic.png",
            r"//server/share/pic.png",
            r"\\?\UNC\server\share\pic.png",
            r"\\.\unc\server\share\pic.png",
        ] {
            assert!(is_unc_path(Path::new(unc)), "{unc}");
        }
        for local in [
            r"C:\Users\me\Pictures\a.png",
            r"D:\Photos\b.webp",
            r"\\?\C:\Users\me\Pictures\long.png",
            r"relative\photo.jpg",
        ] {
            assert!(!is_unc_path(Path::new(local)), "{local}");
        }
    }

    #[test]
    fn formats_cli_messages_cleanly() {
        let p = Path::new(r"D:\Photos\Poster.webp");
        assert_eq!(
            cli_error_message(
                p,
                &OpenFailure::TooLarge {
                    width: 30_000,
                    height: 20_000
                }
            ),
            "Poster.webp is too large to open. It is 30,000 x 20,000 pixels. Make it smaller, then try again."
        );
        assert_eq!(
            cli_error_message(Path::new("Notes.txt"), &OpenFailure::UnsupportedKind),
            "Facet can't open Notes.txt. It opens PNG, JPG, BMP and WebP pictures."
        );
        assert_eq!(
            cli_error_message(Path::new("Cut off.jpg"), &OpenFailure::Broken),
            "Couldn't open Cut off.jpg. The file is damaged or isn't a picture."
        );
    }
}
