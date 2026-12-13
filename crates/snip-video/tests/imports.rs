//! Which DLLs facet-video.exe loads at start, read from its import
//! tables: Media Foundation's `mfplat.dll` at start, so that on an "N" edition of Windows the
//! helper cannot start and Core says why (see the build script); the DLLs it needs only
//! sometimes at their first use; and never the HLSL compiler, as its shaders are embedded.

#![allow(clippy::unwrap_used)]

/// Names of the DLLs in the import table and in the delay-load import table of a 64-bit
/// program, lower case.
fn imports(image: &[u8]) -> (Vec<String>, Vec<String>) {
    let u16_at = |o: usize| usize::from(u16::from_le_bytes([image[o], image[o + 1]]));
    let u32_at = |o: usize| u32::from_le_bytes(image[o..o + 4].try_into().unwrap()) as usize;
    let pe = u32_at(0x3C);
    assert_eq!(&image[pe..pe + 4], b"PE\0\0");
    let (sections, optional) = (u16_at(pe + 6), pe + 24);
    assert_eq!(u16_at(optional), 0x20B, "a PE32+ image");
    let section_table = optional + u16_at(pe + 20);
    let offset = |rva: usize| {
        (0..sections)
            .map(|i| section_table + 40 * i)
            .find_map(|s| {
                let (size, start, raw) = (u32_at(s + 8), u32_at(s + 12), u32_at(s + 20));
                (start..start + size)
                    .contains(&rva)
                    .then(|| rva - start + raw)
            })
            .unwrap()
    };
    let name = |rva: usize| {
        let at = offset(rva);
        let len = image[at..].iter().position(|&b| b == 0).unwrap();
        String::from_utf8_lossy(&image[at..at + len]).to_lowercase()
    };
    // Each table: descriptors of `size` bytes with the DLL name's address at `field`,
    // up to one of zeros. Data directories 1 (imports) and 13 (delay-load imports).
    let table = |directory: usize, size: usize, field: usize| {
        let mut names = Vec::new();
        let rva = u32_at(optional + 112 + 8 * directory);
        if rva != 0 {
            let mut at = offset(rva);
            while u32_at(at + field) != 0 {
                names.push(name(u32_at(at + field)));
                at += size;
            }
        }
        names
    };
    (table(1, 20, 12), table(13, 32, 4))
}

#[test]
fn mfplat_loads_at_start_and_the_occasional_dlls_at_first_use() {
    let image = std::fs::read(env!("CARGO_BIN_EXE_facet-video")).unwrap();
    let (eager, delayed) = imports(&image);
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
