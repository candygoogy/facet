//! Puts snip's app icon (`assets/snip.ico`) in `facet-video.exe` as icon resource 1, which
//! Explorer and Task Manager show, and a version resource naming the program "Facet".

use std::error::Error;
use std::path::Path;

#[path = "../build_support.rs"]
mod build_support;

/// DLLs facet-video.exe loads at first use instead of before `main`: UI
/// Automation's `UiaClientsAreListening` before the control bar speaks, Media Foundation's
/// reader and writer and `PropVariantToUInt64` on the media workers (recorder, player, trim),
/// MMCSS (`avrt.dll`) and `winmm.dll` only on recording or audio paths, `shell32.dll` only
/// for Explorer/file dialogs, and the graphics/DWM stack (`d3d11.dll`, `dxgi.dll`,
/// `d2d1.dll`, `dcomp.dll`, `dwrite.dll`, `dwmapi.dll`) which a forwarding launch
/// (`facet-video clip <path>` while one already runs) never calls.
/// `mfplat.dll` stays loaded at start, on purpose: the helper's main thread needs it before
/// it is ready anyway (`MFCreateDXGIDeviceManager` for its device), and on an "N" edition of
/// Windows, which lacks it, the helper then cannot start (`STATUS_DLL_NOT_FOUND`), which
/// Core turns into its "Screen recording isn't available" message. Delay-loaded, the
/// missing DLL would instead crash the helper at its first call, a plain "stopped" message.
const DELAY_LOAD: &[&str] = &[
    "uiautomationcore.dll",
    "mfreadwrite.dll",
    "propsys.dll",
    "winmm.dll",
    "avrt.dll",
    "shell32.dll",
    "d3d11.dll",
    "dxgi.dll",
    "d2d1.dll",
    "dcomp.dll",
    "dwrite.dll",
    "dwmapi.dll",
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
        "facet-video.exe",
    )
}
