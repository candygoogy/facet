//! Setup publishes tasks. Core applies Open with on a worker.

use std::io;
use std::path::Path;

use snip_geometry::{RectF, Size};
use snip_render::{Backend, ICON_FONT, Renderer, TextAlign, TextStyle};
use snip_win::taskbar::{self, Task};
use snip_win::{Store, open_with, screenclip};

mod live;
pub(crate) use live::Live;

/// This argument is consumed before normal command dispatch, never forwarded.
pub const INSTALL: &str = "--register-shell";
const FOLDER: &str = "Facet.Shell";

/// Setup only publishes tasks. Core alone reads the migrated settings.
pub fn install(exe: &Path) -> Result<(), String> {
    if cfg!(any(test, feature = "test-hooks")) || !open_with::normal_rights() {
        return Err("Shell registration requires the installed program".into());
    }
    register(exe, &mut Windows)
}

/// Called after all copies have stopped. Missing files are already clean.
/// Returns whether every Open with entry, the taskbar's list and every icon was removed.
pub fn uninstall(exe: &Path) -> Result<bool, String> {
    if cfg!(any(test, feature = "test-hooks")) {
        return Ok(true);
    }
    if !open_with::normal_rights() {
        return Err("Use the normal desktop to remove Facet".into());
    }
    remove(exe, crate::system_store().as_mut(), &mut Windows)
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
            put_icon(dir, &task.icon(), &icon(&renderer, task)?).map_err(|e| e.to_string())?;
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

fn put_icon(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temp = snip_output::write_unique(dir, &format!("{name}.tmp"), bytes)?;
    std::fs::rename(&temp, dir.join(name)).inspect_err(|_| {
        let _ = std::fs::remove_file(temp);
    })
}

fn register(exe: &Path, shell: &mut dyn Shell) -> Result<(), String> {
    let dir = exe.with_file_name(FOLDER);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    shell.icons(&dir)?;
    shell.publish(exe, &dir)
}

fn remove(exe: &Path, store: &mut dyn Store, shell: &mut dyn Shell) -> Result<bool, String> {
    let dir = exe.with_file_name(FOLDER);
    let mut clean = (0..2).any(|_| open_with::apply(store, exe, false, || shell.changed()).is_ok());
    // What Windows or another program holds on to must not keep Facet installed.
    clean &= (0..2).any(|_| shell.clear().is_ok());
    for task in Task::ALL {
        if let Err(e) = std::fs::remove_file(dir.join(task.icon()))
            && e.kind() != io::ErrorKind::NotFound
        {
            // Another program can hold one.
            clean = false;
        }
    }
    if let Err(e) = std::fs::remove_dir(dir)
        && !matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
        )
    {
        clean = false;
    }
    Ok(clean)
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
