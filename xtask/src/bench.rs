//! `cargo xtask bench [--runs 100] [--idle-minutes 60] [--tool snip|snipping-tool]
//! [--unfocused] [--out <file>]`: builds optimised programs and measures key press to overlay
//! visible, confirm to clipboard ready, then idle memory and CPU.
//! The overlay opens focused, as in real use; `--unfocused` has it open as over a
//! full-screen program, without the focus (as earlier runs did).
//!
//! The numbers count only when the user starts it from their own terminal: the harness
//! writes the priority header line and marks the results `provisional` unless it runs at
//! Normal priority on every core.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::e2e;

const USAGE: &str = "usage: cargo xtask bench [--runs N] [--idle-minutes M] \
                     [--tool snip|snipping-tool] [--unfocused] [--out <file>] [--dir <folder>]";

/// `cargo xtask bench ...`.
pub fn bench(cargo: &OsString, root: &Path, args: &[String]) -> Result<(), String> {
    let mut extra: Vec<OsString> = Vec::new();
    let (mut out, mut dir, mut snipping_tool) = (None, None, false);
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        if flag == "--unfocused" {
            extra.push(flag.into());
            continue;
        }
        let value = it
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--runs" | "--idle-minutes" => {
                value
                    .parse::<u32>()
                    .map_err(|_| format!("{flag} takes a number"))?;
                extra.extend([flag.into(), value.into()]);
            }
            "--tool" => {
                snipping_tool = match value.as_str() {
                    "snip" => false,
                    "snipping-tool" => true,
                    _ => return Err(USAGE.to_owned()),
                };
                extra.extend([flag.into(), value.into()]);
            }
            "--out" => out = Some(PathBuf::from(value)),
            "--dir" => dir = Some(PathBuf::from(value)),
            _ => return Err(USAGE.to_owned()),
        }
    }
    let out = out.unwrap_or_else(|| {
        let name = if snipping_tool {
            "stage-1-bench-snipping-tool.txt"
        } else {
            "stage-1-bench.txt"
        };
        xtask::results_dir().join(name)
    });
    extra.extend(["--out".into(), out.into_os_string()]);
    let dir = dir.unwrap_or_else(|| PathBuf::from(format!("{}-bench", e2e::DEFAULT_DIR)));
    let programs = e2e::build(cargo, root, true)?;
    e2e::run_harness(&programs, "bench", &dir, &extra)
}
