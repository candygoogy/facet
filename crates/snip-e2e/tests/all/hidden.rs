//! `hidden.exe`: what it starts runs on a desktop that is not the user's. Nothing here shows
//! a window, sends input or touches the clipboard, so it runs everywhere.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;

/// `hidden.exe -- hidden.exe --report`, as `key=value` lines. Run again once when
/// `hidden` says the user's clipboard changed (exit 3): the user may have copied something.
fn report() -> Vec<(String, String)> {
    let exe = env!("CARGO_BIN_EXE_hidden");
    for _ in 0..2 {
        let out = Command::new(exe)
            .args(["--timeout-s", "60", "--", exe, "--report"])
            .output()
            .unwrap();
        if out.status.code() == Some(3) {
            continue;
        }
        assert!(
            out.status.success(),
            "hidden exited with {:?}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        return String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.trim().to_owned()))
            .collect();
    }
    panic!("the user's clipboard changed during both runs");
}

fn value<'a>(lines: &'a [(String, String)], key: &str) -> &'a str {
    lines
        .iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str())
}

#[test]
fn a_hidden_desktop_is_never_the_input_desktop() {
    let lines = report();
    let desktop = value(&lines, "desktop");
    assert!(desktop.starts_with("WinSta0\\snip-hidden-"), "{desktop}");
    assert_eq!(value(&lines, "hidden_var"), desktop);
    // Same window station: the input desktop can be named from there, and it is another.
    assert_ne!(value(&lines, "input"), "");
    assert_ne!(format!("WinSta0\\{}", value(&lines, "input")), desktop);
    assert_eq!(
        value(&lines, "clipboard"),
        "",
        "no clipboard use in WinSta0"
    );
}
