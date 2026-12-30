//! Setup publishes the taskbar menu. The optional Open with entry can
//! also change on a worker when Core reads the user's preferences.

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

/// Read before Core's migration. Never create either data folder. A missing
/// preference is off. An unreadable file leaves the registration alone.
fn preference(roaming: &Path) -> Option<bool> {
    let mut file = snip_settings::settings_file(roaming);
    let empty = match std::fs::read_dir(file.parent()?) {
        Ok(mut entries) => entries.next().is_none(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(_) => return None,
    };
    if empty {
        file = snip_settings::legacy_settings_dir(roaming).join("settings.toml");
    }
    match std::fs::read_to_string(&file) {
        Ok(text) => Some(snip_settings::read(&text).ok()?.settings.general.open_with),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

fn saved_choice() -> Option<bool> {
    std::env::var_os("APPDATA").and_then(|root| preference(Path::new(&root)))
}

/// Called by Setup alone.
pub fn install(exe: &Path) -> Result<(), String> {
    if cfg!(any(test, feature = "test-hooks")) || !open_with::normal_rights() {
        return Err("Shell registration requires the installed program".into());
    }
    register(
        exe,
        saved_choice(),
        crate::system_store().as_mut(),
        &mut Windows,
    )
}

/// Called after all copies have stopped. Missing files are already clean.
pub fn uninstall(exe: &Path) -> Result<(), String> {
    if cfg!(any(test, feature = "test-hooks")) {
        return Ok(());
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

fn associate(
    exe: &Path,
    store: &mut dyn Store,
    shell: &mut dyn Shell,
    on: bool,
    setup: bool,
) -> Result<(), String> {
    open_with::apply(store, exe, on, setup, || shell.changed()).map_err(|e| e.to_string())
}

fn register(
    exe: &Path,
    choice: Option<bool>,
    store: &mut dyn Store,
    shell: &mut dyn Shell,
) -> Result<(), String> {
    let dir = exe.with_file_name(FOLDER);
    let result = choice
        .map(|on| associate(exe, store, shell, on, true))
        .transpose();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    shell.icons(&dir)?;
    shell.publish(exe, &dir)?;
    result.map(|_| ())
}

fn remove(exe: &Path, store: &mut dyn Store, shell: &mut dyn Shell) -> Result<(), String> {
    let dir = exe.with_file_name(FOLDER);
    let result = associate(exe, store, shell, false, true);
    shell.clear()?;
    for task in Task::ALL {
        if let Err(e) = std::fs::remove_file(dir.join(task.icon()))
            && e.kind() != io::ErrorKind::NotFound
        {
            return Err(e.to_string());
        }
    }
    if let Err(e) = std::fs::remove_dir(dir)
        && !matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
        )
    {
        return Err(e.to_string());
    }
    result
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
