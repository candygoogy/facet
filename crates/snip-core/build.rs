//! Embeds `snip.manifest` in `facet.exe` and in this crate's test programs: comctl32's
//! version 6, which has the editor's task dialog (`TaskDialogIndirect`).
//! The MSVC linker merges it with the manifest it makes itself (`asInvoker`, as without
//! one). Other toolchains get none; `snip_win::ask_unsaved` then falls back to a message
//! box.
//!
//! Also puts snip's app icon (`assets/snip.ico`) in `facet.exe` as icon resource 1, the
//! one Explorer, the taskbar and the tray show, and a version resource naming the program
//! "Facet" (snip-ui's build script does the same for `facet-ui.exe`).

use std::error::Error;
use std::path::Path;

/// DLLs facet.exe loads at first use instead of before `main`: UI Automation once a client
/// such as Narrator asks a window for its tree or a corner card asks whether one listens,
/// `PlaySoundW` once a capture plays its sound; and everything a launch that only hands its
/// command to the running Core (`ms-screenclip:`, `facet.exe capture`, the Start menu) never
/// calls: Direct3D, DXGI, Direct2D, DirectComposition, DirectWrite, DWM, the shell, the
/// session notices and MMCSS. Core's own start calls each of those (the overlay's warm-up,
/// the tray, `WTSRegisterSessionNotification`). IMM32 is only needed with a CJK
/// input layout, at focus time before the window takes any keys.
const DELAY_LOAD: &[&str] = &[
    "uiautomationcore.dll",
    "winmm.dll",
    "imm32.dll",
    "d3d11.dll",
    "dxgi.dll",
    "d2d1.dll",
    "dcomp.dll",
    "dwrite.dll",
    "dwmapi.dll",
    "shell32.dll",
    "wtsapi32.dll",
    "avrt.dll",
];

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=snip.manifest");
    println!("cargo:rerun-if-changed=build.rs");
    let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") else {
        return Ok(());
    };
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        embed_icon(Path::new(&dir))?;
    }
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc");
    if !msvc {
        return Ok(());
    }
    delay_load(DELAY_LOAD);
    let manifest = Path::new(&dir).join("snip.manifest");
    for targets in ["bins", "tests"] {
        println!("cargo:rustc-link-arg-{targets}=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-{targets}=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
    Ok(())
}

/// Links `dlls` into this crate's programs as delay-loaded (`/DELAYLOAD`, with the linker's
/// helper `delayimp.lib`): Windows loads each at its first call instead of before `main`.
/// The `windows` crate's imports are `raw-dylib` function imports, which the MSVC linker
/// delay-loads like any other. Only for DLLs every Windows has: a missing one would fail at
/// that first call, as an exception, instead of at start.
fn delay_load(dlls: &[&str]) {
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
    for dll in dlls {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
    }
}

/// Compiles an .rc naming the workspace's `assets/snip.ico` as icon 1, with the version
/// resource, and links it into this crate's programs (not its tests).
fn embed_icon(crate_dir: &Path) -> Result<(), Box<dyn Error>> {
    let icon = crate_dir.join("../../assets/snip.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let rc = Path::new(&std::env::var("OUT_DIR")?).join("icon.rc");
    // Forward slashes: in an .rc string a backslash starts an escape.
    let path = icon.display().to_string().replace('\\', "/");
    let version = version_info("facet.exe");
    std::fs::write(&rc, format!("1 ICON \"{path}\"\n{version}"))?;
    embed_resource::compile(&rc, embed_resource::NONE).manifest_required()?;
    Ok(())
}

/// The .rc lines of a VERSIONINFO resource: Task Manager, Startup apps and the file's
/// Properties show `FileDescription` and `ProductName` ("Facet") instead of the file name.
/// Numbers instead of winver.h's names, so the .rc needs no include path.
fn version_info(file_name: &str) -> String {
    let part = |name: &str| std::env::var(name).unwrap_or_else(|_| "0".to_owned());
    let (major, minor, patch) = (
        part("CARGO_PKG_VERSION_MAJOR"),
        part("CARGO_PKG_VERSION_MINOR"),
        part("CARGO_PKG_VERSION_PATCH"),
    );
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let internal = file_name.trim_end_matches(".exe");
    format!(
        "1 VERSIONINFO\n\
         FILEVERSION {major},{minor},{patch},0\n\
         PRODUCTVERSION {major},{minor},{patch},0\n\
         FILEFLAGSMASK 0x3F\n\
         FILEFLAGS 0x0\n\
         FILEOS 0x40004\n\
         FILETYPE 0x1\n\
         FILESUBTYPE 0x0\n\
         BEGIN\n\
         BLOCK \"StringFileInfo\"\n\
         BEGIN\n\
         BLOCK \"040904B0\"\n\
         BEGIN\n\
         VALUE \"CompanyName\", \"candygoogy\"\n\
         VALUE \"FileDescription\", \"Facet\"\n\
         VALUE \"FileVersion\", \"{version}\"\n\
         VALUE \"InternalName\", \"{internal}\"\n\
         VALUE \"LegalCopyright\", \"Copyright (c) 2026 candygoogy\"\n\
         VALUE \"OriginalFilename\", \"{file_name}\"\n\
         VALUE \"ProductName\", \"Facet\"\n\
         VALUE \"ProductVersion\", \"{version}\"\n\
         END\n\
         END\n\
         BLOCK \"VarFileInfo\"\n\
         BEGIN\n\
         VALUE \"Translation\", 0x409, 1200\n\
         END\n\
         END\n"
    )
}
