//! `cargo xtask bench [--runs 100] [--idle-minutes 60] [--tool snip|snipping-tool]
//! [--unfocused] [--gap-seconds N] [--region full] [--out <file>]`: builds the shipped
//! programs (`e2e::build`) and measures key press to overlay visible, confirm to clipboard
//! ready, then idle memory and CPU. `--region full` measures whole-screen captures instead
//! (PrtScn taking the whole screen at once: to the clipboard, to the saved file, Core's read
//! and copy, peak private bytes; see the harness).
//! The overlay opens focused, as in real use; `--unfocused` has it open as over a
//! full-screen program, without the focus (as earlier runs did).
//! `--gap-seconds N` leaves N idle seconds, with no input, before each key press, so each
//! press comes after Core's idle trim (10 s after the last drawing) when it is on: the trim
//! is on by default (`SNIP_IDLE_TRIM=0` turns it off for A/B comparison).
//!
//! The numbers count only when the user starts it from their own terminal: the harness
//! writes the priority header line and marks the results `provisional` unless it runs at
//! Normal priority on every core.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::e2e;

const USAGE: &str = "usage: cargo xtask bench [--runs N] [--idle-minutes M] \
                     [--tool snip|snipping-tool] [--unfocused] [--gap-seconds N] [--region full] \
                     [--out <file>] [--dir <folder>]";

/// `cargo xtask bench ...`.
pub fn bench(cargo: &OsString, root: &Path, args: &[String]) -> Result<(), String> {
    let mut extra: Vec<OsString> = Vec::new();
    let (mut out, mut dir, mut snipping_tool, mut gap) = (None, None, false, 0u32);
    let mut full = false;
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
            "--runs" | "--idle-minutes" | "--gap-seconds" => {
                let n = value
                    .parse::<u32>()
                    .map_err(|_| format!("{flag} takes a number"))?;
                if flag == "--gap-seconds" {
                    gap = n;
                }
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
            "--region" => {
                full = match value.as_str() {
                    "full" => true,
                    "selection" => false,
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
        let tool = if snipping_tool { "-snipping-tool" } else { "" };
        // A run with a gap is not written over the plain benchmark's results.
        let gap = if gap > 0 {
            format!("-gap{gap}s")
        } else {
            String::new()
        };
        let region = if full { "-full" } else { "" };
        xtask::results_dir().join(format!("stage-1-bench{tool}{region}{gap}.txt"))
    });
    extra.extend(["--out".into(), out.into_os_string()]);
    let dir = dir.unwrap_or_else(|| PathBuf::from(format!("{}-bench", e2e::DEFAULT_DIR)));
    let programs = e2e::build(cargo, root, true)?;
    e2e::run_harness(&programs, "bench", &dir, &extra)
}
