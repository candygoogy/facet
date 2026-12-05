//! Text a person reads uses the typographic apostrophe (’,
//! U+2019), never a straight one. Facet's visible strings are `&str` constants in the
//! crates' sources, so this scans every such constant (one line or continued over several)
//! for a straight apostrophe between two letters ("can't", "Facet's"). The test harness's
//! own crate is left out: its strings are for the developer, not for a person using Facet.

use std::path::{Path, PathBuf};

/// Crates whose strings no user of Facet reads.
const SKIPPED: [&str; 1] = ["snip-e2e"];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The `&str` constants of `text`: each constant's name and its string's contents.
fn str_constants(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("const ") {
        rest = &rest[at + "const ".len()..];
        let Some(colon) = rest.find(':') else { break };
        let name = rest[..colon].trim().to_owned();
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            continue;
        }
        let after = rest[colon + 1..].trim_start();
        let Some(after) = after.strip_prefix('&') else {
            continue;
        };
        let after = after.trim_start();
        let after = after.strip_prefix("'static").unwrap_or(after).trim_start();
        let Some(after) = after.strip_prefix("str") else {
            continue;
        };
        let Some(after) = after.trim_start().strip_prefix('=') else {
            continue;
        };
        let Some(after) = after.trim_start().strip_prefix('"') else {
            continue;
        };
        let mut value = String::new();
        let mut chars = after.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    if let Some(next) = chars.next() {
                        value.push('\\');
                        value.push(next);
                    }
                }
                '"' => break,
                _ => value.push(c),
            }
        }
        found.push((name, value));
    }
    found
}

/// Whether `s` has a straight apostrophe between two letters.
fn straight_between_letters(s: &str) -> bool {
    let c: Vec<char> = s.chars().collect();
    c.windows(3)
        .any(|w| w[0].is_alphabetic() && w[1] == '\'' && w[2].is_alphabetic())
}

#[test]
fn visible_strings_use_the_typographic_apostrophe() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&crates)
        .expect("the crates folder")
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !SKIPPED.contains(&name.as_str()) {
            sources(&entry.path().join("src"), &mut files);
        }
    }
    assert!(
        !files.is_empty(),
        "no sources found under {}",
        crates.display()
    );
    let mut bad = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).expect("a source file");
        for (name, value) in str_constants(&text) {
            if straight_between_letters(&value) {
                bad.push(format!("{}: {name} = {value:?}", file.display()));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "straight apostrophes in visible text (use \u{2019}):\n{}",
        bad.join("\n")
    );
}

#[test]
fn the_scan_reads_one_line_and_continued_constants() {
    let text = "pub const A: &str = \"Facet can't\";\nconst B: &'static str = \"one \\\n    two\";\nconst C: u32 = 3;";
    let found = str_constants(text);
    assert_eq!(found.len(), 2);
    assert!(straight_between_letters(&found[0].1));
    assert!(!straight_between_letters(&found[1].1));
    assert!(!straight_between_letters("Facet\u{2019}s"));
}
