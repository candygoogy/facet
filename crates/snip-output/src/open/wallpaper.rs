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
/// revision there. Keep the last accepted background on failure. Only a fixed step name
/// is returned for logging, never a path or a decoder error.
pub fn load(
    capture: Option<Rect>,
    editor: Rect,
    ready: impl FnOnce(Result<Arc<Wallpaper>, &'static str>) + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    spawn(move || current(capture, editor), ready)
}

fn spawn(
    query: impl FnOnce() -> Option<Source> + Send + 'static,
    ready: impl FnOnce(Result<Arc<Wallpaper>, &'static str>) + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("frame-wallpaper".into())
        .spawn(move || {
            let source = Com::init(COINIT_APARTMENTTHREADED)
                .map_err(|_| "initialise")
                .and_then(|_com| query().ok_or("query"));
            ready(source.and_then(resolve).map(Arc::new));
        })
}

fn resolve(source: Source) -> Result<Wallpaper, &'static str> {
    byte_len(source.monitor.size()).ok_or("monitor size")?;
    let image = match source.file {
        None => None,
        Some(path) => {
            if is_device_or_reserved_path(&path) || !local_image(&path) {
                return Err("check source");
            }
            // Windows can return an extensionless transcoded file. Use Open's
            // checked header and same-handle decoder without an extension test.
            let file = open_real_file(&path).map_err(|_| "open")?;
            Some(open_picture_handle(file).map_err(|_| "decode")?)
        }
    };
    Wallpaper::new(
        source.monitor,
        source.desktop,
        source.position,
        source.rgb,
        image,
    )
    .ok_or("compose")
}

#[cfg(test)]
mod tests;
