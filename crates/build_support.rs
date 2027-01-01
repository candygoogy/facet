//! DLL delay loading, icons and version resources for the Facet executables.

use std::error::Error;
use std::path::Path;

/// Links `dlls` into this crate's programs as delay-loaded (`/DELAYLOAD`, with the linker's
/// helper `delayimp.lib`): Windows loads each at its first call instead of before `main`.
/// The `windows` crate's imports are `raw-dylib` function imports, which the MSVC linker
/// delay-loads like any other. Only for DLLs every Windows has: a missing one would fail at
/// that first call, as an exception, instead of at start.
pub fn delay_load(dlls: &[&str]) {
    println!("cargo:rustc-link-arg-bins=delayimp.lib");
    for dll in dlls {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
    }
}

/// Compiles an .rc naming the workspace's `assets/snip.ico` as icon 1, with the version
/// resource, and links it into this crate's programs (not its tests).
pub fn embed_icon(crate_dir: &Path, file_name: &str) -> Result<(), Box<dyn Error>> {
    let icon = crate_dir.join("../../assets/snip.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let rc = Path::new(&std::env::var("OUT_DIR")?).join("icon.rc");
    // Forward slashes: in an .rc string a backslash starts an escape.
    let path = icon.display().to_string().replace('\\', "/");
    let version = version_info(file_name);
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
