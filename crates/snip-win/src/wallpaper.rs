//! Read the current wallpaper for one monitor. No logging of monitor IDs or paths.

use snip_geometry::Rect;
use snip_geometry::frame::wallpaper::Position;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf, Prefix};
use windows::Win32::Foundation::RECT;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE};
use windows::Win32::UI::Shell::{
    DWPOS_CENTER, DWPOS_FILL, DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH, DWPOS_TILE, DesktopWallpaper,
    IDesktopWallpaper,
};
use windows::core::{PCWSTR, PWSTR};

/// Short-lived result for the decode worker only. No Debug or persistence.
pub struct Source {
    /// Chosen monitor in physical desktop pixels.
    pub monitor: Rect,
    /// Union of attached monitors, for Span.
    pub desktop: Rect,
    /// Desktop RGB, also used for Fit bars.
    pub rgb: [u8; 3],
    /// Windows wallpaper mapping.
    pub position: Position,
    /// Empty only when Windows reports a solid background.
    pub file: Option<PathBuf>,
}

struct TaskString(PWSTR);

impl Drop for TaskString {
    fn drop(&mut self) {
        // SAFETY: the two shell methods transfer one task-allocated string to us.
        unsafe { CoTaskMemFree(Some(self.0.0.cast())) }
    }
}

/// Query on the COM-initialized worker only. A capture has priority over the editor.
/// An explicit monitor ID also resolves the slideshow's current slide.
pub fn current(capture: Option<Rect>, editor: Rect) -> Option<Source> {
    // SAFETY: all shell objects and returned strings stay on this thread. The IDs
    // are owned, nul-terminated COM strings and live through the final GetWallpaper.
    unsafe {
        let shell: IDesktopWallpaper =
            CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).ok()?;
        let mut displays = Vec::new();
        for index in 0..shell.GetMonitorDevicePathCount().ok()? {
            let id = TaskString(shell.GetMonitorDevicePathAt(index).ok()?);
            if id.0.is_null() {
                return None;
            }
            // Windows also lists monitors that were attached before. It answers S_FALSE
            // with an empty RECT or E_FAIL for those: only the attached ones count.
            if let Some(rect) = attached(shell.GetMonitorRECT(PCWSTR(id.0.0))) {
                displays.push((id, rect));
            }
        }
        let (id, monitor, desktop) = choose(&displays, capture, editor)?;
        let [r, g, b, _] = shell.GetBackgroundColor().ok()?.0.to_le_bytes();
        let name = TaskString(shell.GetWallpaper(PCWSTR(id.0.0)).ok()?);
        if name.0.is_null() {
            return None;
        }
        let path = name.0.as_wide();
        let (file, position) = if path.is_empty() {
            (None, Position::Center)
        } else {
            let position = match shell.GetPosition().ok()? {
                DWPOS_CENTER => Position::Center,
                DWPOS_TILE => Position::Tile,
                DWPOS_STRETCH => Position::Stretch,
                DWPOS_FIT => Position::Fit,
                DWPOS_FILL => Position::Fill,
                DWPOS_SPAN => Position::Span,
                _ => return None,
            };
            (Some(PathBuf::from(OsString::from_wide(path))), position)
        };
        Some(Source {
            monitor,
            desktop,
            rgb: [r, g, b],
            position,
            file,
        })
    }
}

fn attached(answer: windows::core::Result<RECT>) -> Option<Rect> {
    let r = answer.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some(Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    })
}

fn choose<T>(
    displays: &[(T, Rect)],
    capture: Option<Rect>,
    editor: Rect,
) -> Option<(&T, Rect, Rect)> {
    let overlap = |a: Rect, b: Rect| {
        a.intersect(&b)
            .map_or(0, |r| u64::from(r.width()) * u64::from(r.height()))
    };
    let mut best = (0, 0);
    let mut selected = None;
    let mut desktop = Rect::default();
    for (id, rect) in displays {
        desktop = desktop.union(rect);
        let score = (
            capture.map_or(0, |c| overlap(c, *rect)),
            overlap(editor, *rect),
        );
        if score > best {
            best = score;
            selected = Some((id, *rect));
        }
    }
    selected.map(|(id, rect)| (id, rect, desktop))
}

fn drive_and_parts(path: &Path) -> Option<(u8, impl Iterator<Item = Component<'_>>)> {
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else {
        return None;
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return None;
    };
    if parts.next() != Some(Component::RootDir)
        || !parts.clone().all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some((drive, parts))
}

/// Reject UNC, mapped shares, links and offline placeholders before decoding.
/// Check ancestors from the root down so a directory link isn't followed.
pub fn local_image(path: &Path) -> bool {
    let Some((drive, parts)) = drive_and_parts(path) else {
        return false;
    };
    let root = [u16::from(drive), 58, 92, 0];
    // SAFETY: a drive letter, colon, trailing backslash and terminating nul.
    let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    if !matches!(kind, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK) {
        return false;
    }
    let blocked = FILE_ATTRIBUTE_OFFLINE.0
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
        | FILE_ATTRIBUTE_RECALL_ON_OPEN.0
        | FILE_ATTRIBUTE_REPARSE_POINT.0;
    let mut prefix = PathBuf::from(format!("{}:\\", char::from(drive)));
    for part in parts {
        prefix.push(part);
        let Ok(meta) = prefix.symlink_metadata() else {
            return false;
        };
        if meta.file_attributes() & blocked != 0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests;
