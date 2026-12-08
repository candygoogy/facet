//! Tests for `xtask::paths`.

use xtask::paths::{scan_bytes, scan_text};

#[test]
fn detects_case_insensitive_forward_and_back_slashes_and_ignores_clean_lines() {
    let back = ["prefix ", "D:\\", "Work", "space\\Projects\\snip"].concat();
    let fwd = ["d://", "work", "space/Docs/snip"].concat();
    let clean = "normal line with D:\\Other\\path and /workspace/relative";
    let text = format!("{clean}\n{back}\n{fwd}\n");

    let hits = scan_text(&text);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].0, 2);
    assert_eq!(hits[1].0, 3);
}

#[test]
fn skips_binary_files() {
    let mut payload = b"\x00binary ".to_vec();
    payload.extend_from_slice(["D:\\", "Work", "space\\foo"].concat().as_bytes());
    assert!(scan_bytes("blob.bin", &payload).is_empty());
}
