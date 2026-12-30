//! Resolve one wallpaper snapshot on demand. No disk cache, no path in
//! diagnostics and no second look at the desktop on redo, copy or save.

use snip_geometry::Rect;
use snip_geometry::frame::{byte_len, wallpaper::Wallpaper};
use snip_win::wallpaper::{Source, current, local_image};
use std::{
    io,
    sync::Arc,
    thread::{self, JoinHandle},
};
use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;

use super::{Com, is_device_or_reserved_path, open_picture_handle, open_real_file};

/// Run after the user chooses Wallpaper. Both rectangles are physical desktop
/// coordinates. Send the result back to the requesting editor, checking its
/// revision there. On a spawn error or None keep the last accepted background.
pub fn load(
    capture: Option<Rect>,
    editor: Rect,
    ready: impl FnOnce(Option<Arc<Wallpaper>>) + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    spawn(move || current(capture, editor), ready)
}

fn spawn(
    query: impl FnOnce() -> Option<Source> + Send + 'static,
    ready: impl FnOnce(Option<Arc<Wallpaper>>) + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("frame-wallpaper".into())
        .spawn(move || {
            let source = Com::init(COINIT_APARTMENTTHREADED)
                .ok()
                .and_then(|_com| query());
            ready(source.and_then(resolve).map(Arc::new));
        })
}

fn resolve(source: Source) -> Option<Wallpaper> {
    byte_len(source.monitor.size())?;
    let image = match source.file {
        None => None,
        Some(path) => {
            if is_device_or_reserved_path(&path) || !local_image(&path) {
                return None;
            }
            // Windows can return an extensionless transcoded file. Use Open's
            // checked header and same-handle decoder without an extension test.
            Some(open_picture_handle(open_real_file(&path).ok()?).ok()?)
        }
    };
    Wallpaper::new(
        source.monitor,
        source.desktop,
        source.position,
        source.rgb,
        image,
    )
}

#[cfg(test)]
mod tests;
