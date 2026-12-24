//! Puts snip's app icon (`assets/snip.ico`) in `facet-video.exe` as icon resource 1, which
//! Explorer and Task Manager show, and a version resource naming the program "Facet".
//! Copied from snip-ui's build script, which does the same for `facet-ui.exe`.

use std::error::Error;
use std::path::Path;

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
    if !std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        return Ok(());
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc") {
        delay_load(DELAY_LOAD);
    }
    let icon = Path::new(&std::env::var("CARGO_MANIFEST_DIR")?).join("../../assets/snip.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let rc = Path::new(&std::env::var("OUT_DIR")?).join("icon.rc");
    // Forward slashes: in an .rc string a backslash starts an escape.
    let path = icon.display().to_string().replace('\\', "/");
    let version = version_info("facet-video.exe");
    std::fs::write(&rc, format!("1 ICON \"{path}\"\n{version}"))?;
    embed_resource::compile(&rc, embed_resource::NONE).manifest_required()?;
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
