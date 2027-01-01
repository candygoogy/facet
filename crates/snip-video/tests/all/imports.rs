//! Which DLLs facet-video.exe loads at start, read from its import
//! tables: Media Foundation's `mfplat.dll` at start, so that on an "N" edition of Windows the
//! helper cannot start and Core says why (see the build script); the DLLs it needs only
//! sometimes at their first use; and never the HLSL compiler, as its shaders are embedded.

#[test]
fn mfplat_loads_at_start_and_the_occasional_dlls_at_first_use() {
    let image = std::fs::read(env!("CARGO_BIN_EXE_facet-video")).unwrap();
    let (eager, delayed) = snip_win::test_support::imports(&image);
    assert!(eager.iter().any(|d| d == "mfplat.dll"), "{eager:?}");
    for dll in [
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
    ] {
        assert!(
            !eager.iter().any(|d| d == dll) && delayed.iter().any(|d| d == dll),
            "{dll}: at start {eager:?}, delayed {delayed:?}"
        );
    }
    let compiler = "d3dcompiler_47.dll";
    assert!(!eager.iter().chain(&delayed).any(|d| d == compiler));
}
