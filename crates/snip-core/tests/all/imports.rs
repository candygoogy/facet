//! Which DLLs `facet.exe` loads at start, read from its PE32+ import tables:
//! the DLLs listed in `build.rs`'s `DELAY_LOAD` load only at first use,
//! and networking or runtime shader-compiler DLLs are never imported at all.

#[test]
fn occasional_dlls_are_delay_loaded_and_forbidden_dlls_are_absent() {
    let image = std::fs::read(env!("CARGO_BIN_EXE_facet")).unwrap();
    let (eager, delayed) = snip_win::test_support::imports(&image);
    assert!(!eager.is_empty(), "expected eager imports in facet.exe");

    // The occasional ones, and everything a launch that only forwards to the running Core
    // never calls (the graphics stack, DWM, the shell, session notices, MMCSS).
    for dll in [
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
    ] {
        assert!(
            !eager.iter().any(|d| d == dll) && delayed.iter().any(|d| d == dll),
            "{dll}: eager {eager:?}, delayed {delayed:?}"
        );
    }

    for forbidden in [
        "ws2_32.dll",
        "winhttp.dll",
        "wininet.dll",
        "dnsapi.dll",
        "d3dcompiler_47.dll",
    ] {
        assert!(
            !eager.iter().chain(&delayed).any(|d| d == forbidden),
            "forbidden DLL {forbidden} imported: eager {eager:?}, delayed {delayed:?}"
        );
    }
}
