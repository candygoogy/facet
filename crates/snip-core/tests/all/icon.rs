//! `facet.exe` carries the app icon (the build script embeds `assets/snip.ico`), so
//! Explorer, the taskbar and the tray show it rather than Windows' stock one, and a version
//! resource, so Task Manager and Startup apps name it "Facet".

use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::UI::Shell::ExtractIconExW;
use windows::core::HSTRING;

#[test]
fn facet_exe_has_an_icon() {
    let exe = HSTRING::from(env!("CARGO_BIN_EXE_facet"));
    // SAFETY: index -1 with no output arrays only counts the file's icons.
    let icons = unsafe { ExtractIconExW(&exe, -1, None, None, 0) };
    assert!(icons >= 1, "facet.exe has {icons} icons");
}

#[test]
fn facet_exe_names_itself_facet() {
    let exe = HSTRING::from(env!("CARGO_BIN_EXE_facet"));
    // SAFETY: plain call on a path that lives through it.
    let size = unsafe { GetFileVersionInfoSizeW(&exe, None) };
    assert!(size > 0, "facet.exe has no version resource");
    let mut block = vec![0u8; size as usize];
    // SAFETY: `block` holds `size` bytes, as the call was told.
    unsafe { GetFileVersionInfoW(&exe, None, size, block.as_mut_ptr().cast()) }.unwrap();
    let value = |name: &str| -> String {
        let path = HSTRING::from(format!(r"\StringFileInfo\040904B0\{name}"));
        let mut text = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: `block` came from GetFileVersionInfoW and outlives `text`, which points
        // into it, `len` UTF-16 units long with the terminating zero.
        let found = unsafe { VerQueryValueW(block.as_ptr().cast(), &path, &mut text, &mut len) };
        assert!(found.as_bool() && len > 0, "no {name}");
        // SAFETY: as above.
        let units = unsafe { std::slice::from_raw_parts(text.cast::<u16>(), len as usize - 1) };
        String::from_utf16_lossy(units)
    };
    assert_eq!(value("FileDescription"), "Facet");
    assert_eq!(value("CompanyName"), "candygoogy");
    assert_eq!(value("LegalCopyright"), "Copyright (c) 2026 candygoogy");
    assert_eq!(value("ProductName"), "Facet");
    assert_eq!(value("OriginalFilename"), "facet.exe");
    assert_eq!(value("FileVersion"), env!("CARGO_PKG_VERSION"));
}
