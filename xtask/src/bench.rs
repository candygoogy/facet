//! `cargo xtask bench [--runs 100] [--idle-minutes 60] [--tool snip|snipping-tool]
//! [--unfocused] [--gap-seconds N] [--scenario picker|pin] [--region full] [--out <file>]`: builds the shipped
//! programs (`e2e::build`) and measures key press to overlay visible, confirm to clipboard
//! ready, then idle memory and CPU. `--region full` measures whole-screen captures instead
//! (PrtScn taking the whole screen at once: to the clipboard, to the saved file, Core's read
//! and copy, peak private bytes; see the harness).
//! For focused Facet runs, `--scenario picker` measures Win+Shift+C to the picker bar
//! and `--scenario pin` measures Ctrl+T to a composed pin. Neither takes a clipboard
//! sample. Both omit the idle hour unless explicitly requested.
//! The overlay opens focused, as in real use; `--unfocused` has it open as over a
//! full-screen program, without the focus (as earlier runs did).
//! `--gap-seconds N` leaves N idle seconds, with no input, before each key press, so each
//! press comes after Core's idle trim (10 s after the last drawing). `--pause-s N` is the
//! same option under another name.
//! `--prefix-lead-ms N` holds Win+Shift N ms before the S (default 5, as every earlier run;
//! real presses hold them about 80 to 500 ms, `cargo xtask uselog`), so work Facet does at
//! the prefix shows. `--grant-foreground` has the pattern, in front, let Facet take the
//! foreground right before each S: with injected keys alone the bench's opens were never
//! activated inside the show, while most real opens are. The report counts which path each
//! open took (`activation in_show= in_take_foreground=`).
//! `--trigger uri` opens the overlay with `facet.exe --uri ms-screenclip:...` (what Windows
//! runs for PrtScn's link; no Default apps setting needed) instead of Win+Shift+S: no
//! prefix, so with `--pause-s 15` or more each open is a cold one. `key_to_overlay_ms` then
//! counts from the launch; `shown_ms` is Core's own time from the request. Each run prints
//! `warm_sessions`, `cold_sessions` and `cold_warm_ms`. Facet's logs of the run stay in
//! `<dir>\data\logs`.
//!
//! The numbers count only when the user starts it from their own terminal: the harness
//! writes the priority header line and marks the results `provisional` unless it runs at
//! Normal priority on every core.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::e2e;

const USAGE: &str = "usage: cargo xtask bench [--runs N] [--idle-minutes M] \
                     [--tool snip|snipping-tool] [--unfocused] [--gap-seconds N|--pause-s N] \
                     [--prefix-lead-ms N] [--grant-foreground] [--trigger keys|uri] \
                     [--scenario picker|pin] [--region full] [--out <file>] [--dir <folder>]";

/// `cargo xtask bench ...`.
pub fn bench(cargo: &OsString, root: &Path, args: &[String]) -> Result<(), String> {
    let mut extra: Vec<OsString> = Vec::new();
    let (mut out, mut dir, mut snipping_tool, mut gap) = (None, None, false, 0u32);
    let (mut full, mut lead, mut grant, mut uri) = (false, 5u32, false, false);
    let mut scenario = None;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        if flag == "--unfocused" || flag == "--grant-foreground" {
            grant |= flag == "--grant-foreground";
            extra.push(flag.into());
            continue;
        }
        let value = it
            .next()
            .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--runs" | "--idle-minutes" | "--gap-seconds" | "--pause-s" | "--prefix-lead-ms" => {
                let n = value
                    .parse::<u32>()
                    .map_err(|_| format!("{flag} takes a number"))?;
                match flag.as_str() {
                    "--gap-seconds" | "--pause-s" => gap = n,
                    "--prefix-lead-ms" => lead = n,
                    _ => {}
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
            "--scenario" if matches!(value.as_str(), "picker" | "pin") && scenario.is_none() => {
                scenario = Some(value.as_str());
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
            "--trigger" => {
                uri = match value.as_str() {
                    "keys" => false,
                    "uri" => true,
                    _ => return Err(USAGE.to_owned()),
                };
                extra.extend([flag.into(), value.into()]);
            }
            "--out" => out = Some(PathBuf::from(value)),
            "--dir" => dir = Some(PathBuf::from(value)),
            _ => return Err(USAGE.to_owned()),
        }
    }
    if scenario.is_some()
        && (full || uri || snipping_tool || args.iter().any(|a| a == "--unfocused"))
    {
        return Err(
            "--scenario needs focused Facet with a selection and keyboard shortcuts".to_owned(),
        );
    }
    let out = out.unwrap_or_else(|| {
        let tool = if snipping_tool { "-snipping-tool" } else { "" };
        // A run with a gap is not written over the plain benchmark's results.
        let gap = if gap > 0 {
            format!("-gap{gap}s")
        } else {
            String::new()
        };
        let region = match scenario {
            Some("pin") => "-pin",
            Some("picker") => "-picker",
            _ if full => "-full",
            _ => "",
        };
        // Nor is a run with a longer prefix or the foreground granted.
        let lead = if lead != 5 {
            format!("-lead{lead}ms")
        } else {
            String::new()
        };
        let grant = if grant { "-grant" } else { "" };
        let trigger = if uri { "-uri" } else { "" };
        xtask::results_dir().join(format!(
            "stage-1-bench{tool}{region}{gap}{lead}{grant}{trigger}.txt"
        ))
    });
    extra.extend(["--out".into(), out.into_os_string()]);
    let dir = dir.unwrap_or_else(|| e2e::default_dir("-bench"));
    let programs = e2e::build(cargo, root, true)?;
    e2e::run_harness(&programs, "bench", &dir, &extra)
}
