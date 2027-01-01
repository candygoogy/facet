//! Local workspace path leak check over git-tracked files.
//!
//! Mirrors the `paths` job in `.github/workflows/ci.yml`: no tracked text file may
//! contain a developer-machine path pointing at the local workspace root.

use std::path::Path;
use std::process::Command;

/// A single local-path occurrence inside a tracked file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leak {
    /// Repository-relative path reported by `git ls-files`.
    pub path: String,
    /// 1-based line number of the match.
    pub line: usize,
    /// Trimmed contents of the matching line.
    pub text: String,
}

const WORKSPACE: &str = "workspace";

/// Returns `(line_number, trimmed_line)` for every line in `text` that contains a local
/// drive-letter workspace path (case-insensitive, with `\` or `/`).
pub fn scan_text(text: &str) -> Vec<(usize, String)> {
    // Most source files have no drive separator. Rule those out in bulk before
    // splitting lines and checking the drive letter and folder name.
    if !text.contains(":/") && !text.contains(":\\") {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        if line_has_leak(line) {
            hits.push((idx + 1, line.trim().to_owned()));
        }
    }
    hits
}

/// Scans `bytes` for local workspace paths, skipping binary files (NUL byte in the first
/// 8 KiB or invalid UTF-8), matching `git grep -I`.
pub(crate) fn scan_bytes(path: &str, bytes: &[u8]) -> Vec<Leak> {
    let probe_len = bytes.len().min(8192);
    if bytes[..probe_len].contains(&0) {
        return Vec::new();
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    scan_text(text)
        .into_iter()
        .map(|(line, text)| Leak {
            path: path.to_owned(),
            line,
            text,
        })
        .collect()
}

/// Scans every file tracked by git under `root`.
pub fn check_repo(root: &Path) -> Result<Vec<Leak>, String> {
    let output = Command::new("git")
        .args(["ls-files", "-z"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run `git ls-files`: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "`git ls-files` exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    let mut leaks = Vec::new();
    for entry in output.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let rel = String::from_utf8_lossy(entry);
        let full = root.join(rel.as_ref());
        let bytes = match std::fs::read(&full) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("cannot read `{rel}`: {e}")),
        };
        leaks.extend(scan_bytes(&rel, &bytes));
    }
    Ok(leaks)
}

/// True when `line` contains `d:` followed by one or more `\` or `/` and the workspace
/// folder name (ASCII case-insensitive).
fn line_has_leak(line: &str) -> bool {
    line.to_ascii_lowercase().split("d:").skip(1).any(|s| {
        let folder = s.trim_start_matches(['/', '\\']);
        folder.len() < s.len() && folder.starts_with(WORKSPACE)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_filter_matches_the_line_scan_for_each_separator() {
        for separator in ["/", "\\", "//", "\\/", "/\\", "", " ", "\n/"] {
            for drive in ["d:", "D:", "C:", "D"] {
                let text = format!("text\r\n  {drive}{separator}WoRkSpAcE  \nend");
                let expected: Vec<_> = text
                    .lines()
                    .enumerate()
                    .filter(|(_, line)| line_has_leak(line))
                    .map(|(i, line)| (i + 1, line.trim().to_owned()))
                    .collect();
                assert_eq!(scan_text(&text), expected);
            }
        }
    }
}
