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

#[path = "../build_support.rs"]
mod build_support;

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
    println!("cargo:rerun-if-changed=../build_support.rs");
    let Ok(dir) = std::env::var("CARGO_MANIFEST_DIR") else {
        return Ok(());
    };
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        build_support::embed_icon(Path::new(&dir), "facet.exe")?;
    }
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc");
    if !msvc {
        return Ok(());
    }
    build_support::delay_load(DELAY_LOAD);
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
