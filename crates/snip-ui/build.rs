//! Puts snip's app icon (`assets/snip.ico`) in `facet-ui.exe` as icon resource 1: Explorer
//! and the Start menu shortcut show it, and GPUI loads resource 1 as its windows' icon
//! (title bar, taskbar, Alt+Tab). Also a version resource naming the program "Facet".
//! snip-core's build script does the same for `facet.exe`.

use std::error::Error;
use std::path::Path;

#[path = "../build_support.rs"]
mod build_support;

/// DLLs facet-ui.exe loads at first use instead of before `main`, all from GPUI or the
/// standard library: UI Automation once a client asks a window for its tree,
/// `TaskDialogIndirect` (comctl32 version 6, picked by the activation context as before),
/// `GetUserProfileDirectoryW`, `timeBeginPeriod` while a timed wait runs, ICU's `u_strlen`
/// for a jump list; and the graphics stack, the shell, DWM and IME, which a launch that only
/// hands its window to the copy already running (the Start menu's `facet-ui.exe home`)
/// never calls. The first copy loads them a moment later, as GPUI starts.
const DELAY_LOAD: &[&str] = &[
    "uiautomationcore.dll",
    "comctl32.dll",
    "userenv.dll",
    "winmm.dll",
    "icuuc.dll",
    "d3d11.dll",
    "dxgi.dll",
    "dcomp.dll",
    "dwrite.dll",
    "dwmapi.dll",
    "shell32.dll",
    "imm32.dll",
];

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../build_support.rs");
    if !std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        return Ok(());
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc") {
        build_support::delay_load(DELAY_LOAD);
    }
    build_support::embed_icon(
        Path::new(&std::env::var("CARGO_MANIFEST_DIR")?),
        "facet-ui.exe",
    )
}
