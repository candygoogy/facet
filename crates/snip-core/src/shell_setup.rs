//! Setup's local shell registration command. No ordinary launch touches
//! COM, the registry, the renderer or these files on behalf of this module.

use std::io;
use std::path::Path;

use snip_geometry::{RectF, Size};
use snip_render::{Backend, ICON_FONT, Renderer, TextAlign, TextStyle};
use snip_win::taskbar::{self, Task};
use snip_win::{Store, open_with, screenclip};

/// This argument is consumed before normal command dispatch, never forwarded.
pub const INSTALL: &str = "--register-shell";
const JOURNAL: &str = "open-with.toml";
const FOLDER: &str = "Facet.Shell";

/// Called by Setup alone. Keep the journal beside the installed files so
/// registering before first launch cannot obstruct legacy data migration.
pub fn install(exe: &Path) -> Result<(), String> {
    if cfg!(any(test, feature = "test-hooks")) || !open_with::normal_rights() {
        return Err("Shell registration requires the installed program".into());
    }
    let dir = exe
        .parent()
        .ok_or("Missing application folder")?
        .join(FOLDER);
    let mut store = crate::system_store();
    let mut shell = Windows;
    register(exe, &dir, store.as_mut(), &mut shell)
}

/// Call from uninstall-cleanup after all Facet processes have stopped.
/// Never delete the journal or icons if Windows refuses cleanup.
pub fn uninstall(exe: &Path) -> Result<(), String> {
    if cfg!(any(test, feature = "test-hooks")) {
        return Ok(());
    }
    let dir = exe
        .parent()
        .ok_or("Missing application folder")?
        .join(FOLDER);
    let mut store = crate::system_store();
    remove(&dir, store.as_mut(), &mut Windows)
}

trait Shell {
    fn icons(&mut self, dir: &Path) -> Result<(), String>;
    fn publish(&mut self, exe: &Path, dir: &Path) -> Result<(), String>;
    fn clear(&mut self) -> Result<(), String>;
    fn changed(&mut self);
}

struct Windows;

impl Shell for Windows {
    fn icons(&mut self, dir: &Path) -> Result<(), String> {
        let renderer = Renderer::new(Backend::Software).map_err(|e| e.to_string())?;
        for task in Task::ALL {
            let bytes = icon(&renderer, task)?;
            let name = task.icon();
            let temp = dir.join(format!("{name}.tmp"));
            let write = || -> io::Result<()> {
                use std::io::Write;
                let mut file = std::fs::File::create(&temp)?;
                file.write_all(&bytes)?;
                file.sync_all()?;
                drop(file);
                std::fs::rename(&temp, dir.join(name))
            };
            write().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn publish(&mut self, exe: &Path, dir: &Path) -> Result<(), String> {
        taskbar::install(exe, dir).map_err(|e| e.to_string())
    }

    fn clear(&mut self) -> Result<(), String> {
        taskbar::uninstall().map_err(|e| e.to_string())
    }

    fn changed(&mut self) {
        screenclip::associations_changed();
    }
}

fn register(
    exe: &Path,
    dir: &Path,
    store: &mut dyn Store,
    shell: &mut dyn Shell,
) -> Result<(), String> {
    let journal = dir.join(JOURNAL);
    if dir.try_exists().map_err(|e| e.to_string())?
        && !journal.try_exists().map_err(|e| e.to_string())?
    {
        return Err("The shell folder is already in use".into());
    }
    let result = open_with::install(&journal, store, exe);
    shell.changed();
    result.map_err(|e| e.to_string())?;
    shell.icons(dir)?;
    shell.publish(exe, dir)
}

fn remove(dir: &Path, store: &mut dyn Store, shell: &mut dyn Shell) -> Result<(), String> {
    let journal = dir.join(JOURNAL);
    if !journal.try_exists().map_err(|e| e.to_string())? {
        return Ok(());
    }
    shell.clear()?;
    for task in Task::ALL {
        let name = task.icon();
        for path in [dir.join(&name), dir.join(format!("{name}.tmp"))] {
            if let Err(e) = std::fs::remove_file(path)
                && e.kind() != io::ErrorKind::NotFound
            {
                return Err(e.to_string());
            }
        }
    }
    let restored = open_with::uninstall(&journal, store);
    shell.changed();
    restored.map_err(|e| e.to_string())?;
    match std::fs::remove_dir(dir) {
        Err(e)
            if !matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Err(e.to_string())
        }
        _ => Ok(()),
    }
}

// Explorer can select the exact physical size for the usual taskbar DPIs.
// Paint the same glyph on a self-contained high-contrast field, since an
// .ico, unlike the tray menu, cannot follow a theme switch at paint time.
const SIZES: [u32; 10] = [16, 20, 24, 28, 32, 36, 40, 48, 64, 256];

fn icon(renderer: &Renderer, task: Task) -> Result<Vec<u8>, String> {
    let mut header = vec![0, 0, 1, 0, SIZES.len() as u8, 0];
    let mut payload = Vec::new();
    for size in SIZES {
        let mut target = renderer
            .offscreen(Size { w: size, h: size })
            .map_err(|e| e.to_string())?;
        let mut p = target.begin().map_err(|e| e.to_string())?;
        p.clear([0; 4]);
        let side = size as f32;
        let bounds = RectF {
            left: 0.,
            top: 0.,
            right: side,
            bottom: side,
        };
        p.fill_round_rect(bounds, side * 0.22, [0xc9, 0x5b, 0x07, 255]);
        let style = TextStyle {
            family: ICON_FONT,
            size: (side * 0.75).round(),
            weight: 400,
            align: TextAlign::Center,
        };
        p.text(task.glyph(), bounds, &style, [255; 4]);
        p.finish().map_err(|e| e.to_string())?;
        let pixels = target.read_back().map_err(|e| e.to_string())?;
        let png = snip_output::encode_png(&pixels);
        if png.is_empty() {
            return Err("Couldn’t create a taskbar icon".into());
        }
        let offset = 6 + 16 * SIZES.len() + payload.len();
        // ICONDIRENTRY. Zero denotes the 256-pixel image.
        header.extend([size as u8, size as u8, 0, 0, 1, 0, 32, 0]);
        header.extend((png.len() as u32).to_le_bytes());
        header.extend((offset as u32).to_le_bytes());
        payload.extend(png);
    }
    header.extend(payload);
    Ok(header)
}

#[cfg(test)]
mod tests;
