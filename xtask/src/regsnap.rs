//! `cargo xtask regsnap <file>` and `cargo xtask regdiff <before> <after>`:
//! prove that uninstalling puts Windows back exactly. `regsnap` writes the current value of
//! every registry key and value snip can touch (read only); `regdiff` lists the lines that
//! differ between two snapshots.

use std::collections::BTreeMap;

/// Splits a snapshot into `entry -> data` (`key\value = data` splits at the first ` = `).
fn parse(text: &str) -> BTreeMap<&str, &str> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| l.split_once(" = ").unwrap_or((l, "")))
        .collect()
}

/// What a snapshot without an entry means by it: snapshots taken with different footprints
/// (before and after the rename to Facet) list different entries.
const ABSENT: &str = "<absent>";

/// The lines that differ between two snapshots, sorted by entry: `- entry = data` for the
/// before text, `+ entry = data` for the after text. An entry only in one file counts as
/// `<absent>` in the other. Empty when the snapshots are the same.
pub fn diff(before: &str, after: &str) -> Vec<String> {
    let (b, a) = (parse(before), parse(after));
    let mut entries: Vec<&str> = b.keys().chain(a.keys()).copied().collect();
    entries.sort_unstable();
    entries.dedup();
    let mut out = Vec::new();
    for entry in entries {
        let x = b.get(entry).copied().unwrap_or(ABSENT);
        let y = a.get(entry).copied().unwrap_or(ABSENT);
        // Facet never removes shared extension keys. Only additions that
        // regsnap actually inspected and found empty are harmless.
        if x == ABSENT && y == "<empty>" && snip_win::open_with::shared_key(entry) {
            continue;
        }
        if x != y {
            out.push(format!("- {entry} = {x}"));
            out.push(format!("+ {entry} = {y}"));
        }
    }
    out
}

/// `regsnap <file>`: writes the snapshot to `file`.
pub fn regsnap(args: &[String]) -> Result<(), String> {
    let [file] = args else {
        return Err("usage: cargo xtask regsnap <file>".to_owned());
    };
    let text = snip_win::snapshot();
    std::fs::write(file, &text).map_err(|e| format!("cannot write {file}: {e}"))?;
    println!("regsnap: {} lines to {file}", text.lines().count());
    Ok(())
}

/// `regdiff <before> <after>`: prints the differing lines; an error when there are any.
pub fn regdiff(args: &[String]) -> Result<(), String> {
    let [before, after] = args else {
        return Err("usage: cargo xtask regdiff <before> <after>".to_owned());
    };
    let read = |f: &String| std::fs::read_to_string(f).map_err(|e| format!("cannot read {f}: {e}"));
    let lines = diff(&read(before)?, &read(after)?);
    if lines.is_empty() {
        println!("regdiff: no differences");
        return Ok(());
    }
    for l in &lines {
        println!("{l}");
    }
    Err(format!("{} differing line(s)", lines.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = "HKCU\\A = <exists>\nHKCU\\A\\x = dword:1\nHKCU\\A\\y = sz:hi\n";

    #[test]
    fn windows_review_ignore_only_new_empty_shared_keys() {
        let base = r"HKCU\Software\Classes";
        for key in [
            r"Applications",
            r".png",
            r".webp\OpenWithProgids",
            r".mp4\OpenWithProgids",
        ] {
            let line = format!(r"{base}\{key} = <empty>");
            assert!(!diff("", &line.replace("<empty>", "<exists>")).is_empty());
            assert!(diff("", &line).is_empty());
            assert!(!diff(&line, "").is_empty());
            assert!(!diff("", &format!("{line}\n{base}\\{key}\\Facet.Media = sz:")).is_empty());
        }
        for key in [
            r".gif",
            r"Facet.Media",
            r"Applications\facet.exe",
            r".png\other",
        ] {
            assert!(!diff("", &format!(r"{base}\{key} = <empty>")).is_empty());
        }
    }

    #[test]
    fn a_changed_value_is_reported_with_both_sides() {
        let after = BEFORE.replace("dword:1", "dword:0");
        assert_eq!(
            diff(BEFORE, &after),
            ["- HKCU\\A\\x = dword:1", "+ HKCU\\A\\x = dword:0"]
        );
    }

    #[test]
    fn a_value_in_only_one_file_is_reported() {
        let after = BEFORE.replace("HKCU\\A\\y = sz:hi\n", "");
        assert_eq!(
            diff(BEFORE, &after),
            ["- HKCU\\A\\y = sz:hi", "+ HKCU\\A\\y = <absent>"]
        );
        assert_eq!(
            diff(&after, BEFORE),
            ["- HKCU\\A\\y = <absent>", "+ HKCU\\A\\y = sz:hi"]
        );
    }

    #[test]
    fn an_entry_missing_from_one_snapshot_counts_as_absent() {
        // Snapshots taken with different footprints (before and after the rename to Facet).
        let after = format!("{BEFORE}HKCU\\B = <absent>\nHKCU\\B\\z = <absent>\n");
        assert!(diff(BEFORE, &after).is_empty());
        assert!(diff(&after, BEFORE).is_empty());
    }

    #[test]
    fn regdiff_fails_on_differences_and_passes_on_none() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/tmp");
        let _ = std::fs::create_dir_all(&dir);
        let id = std::process::id();
        let (a, b) = (
            dir.join(format!("regdiff-a-{id}.txt")),
            dir.join(format!("regdiff-b-{id}.txt")),
        );
        let (sa, sb) = (a.display().to_string(), b.display().to_string());
        let _ = std::fs::write(&a, BEFORE);
        let _ = std::fs::write(&b, BEFORE);
        let same = regdiff(&[sa.clone(), sb.clone()]);
        let _ = std::fs::write(&b, BEFORE.replace("sz:hi", "sz:ho"));
        let different = regdiff(&[sa, sb]);
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
        assert!(same.is_ok());
        assert!(different.is_err());
    }
}
