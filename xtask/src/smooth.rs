//! `cargo xtask smooth [--only <name,...>] [--no-recorder] [--unfocused] [--split]
//! [--out <file>] [--dir <folder>]`:
//! builds optimised programs and measures how smoothly the overlay, the toast and the corner card
//! move: late frames and input-to-display latency per scenario (`harness smooth`, which
//! documents the method). `--split` runs the split probe instead (`harness split`, backlog
//! row 6).
//!
//! It takes over the screen, the keyboard, the mouse and the clipboard for about two
//! minutes: run it only when nobody uses the PC. Like the benchmark, its numbers count only
//! when the user starts it from their own terminal (the result's header says
//! `provisional` otherwise).

use std::ffi::OsString;
use std::path::PathBuf;

use crate::e2e;

/// What `--help` prints.
pub const USAGE: &str = "\
usage: cargo xtask smooth [--only <name,...>] [--no-recorder] [--unfocused] [--split]
                          [--out <file>] [--dir <folder>]

Measures Facet's smoothness over the full-screen test pattern: every frame Windows composes
(Desktop Duplication), late frames (gaps over 1.5 refresh intervals while the picture
changes; where the pointer moves less often than once per refresh, as in the `125` drags,
longer by the refreshes its moves leave without news) and input-to-display latency of
drags. Takes the screen, keyboard, mouse and clipboard for about two minutes; refuses to
run while a facet.exe runs. The clipboard is put back afterwards. Every overlay opens
focused, as in real use (the pattern's small focus window holds the foreground, so Facet
does not take the pattern for a full-screen program); the report shows how each
scenario's overlays opened, and a scenario fails if one opened otherwise.

Scenarios: entrance, hover bar (slow, fast), mode menu, new rect small and large, resize
corner and edge, move body, extractor drag (a large rectangle on the Text extractor's
overlay, Win+Shift+T; each slow and fast), region drag and extractor drag after still
(slow, after the overlay stood still for 6 s; `--only still`), extractor drag during
no-text card (slow, started as the card a first drag left slides in), esc exit, confirm
toast card, second capture, zones hover (Rectangle mode's zones over the pattern's windows,
with `zones_light = \"always\"`), zones settle (fast and slow, 125 moves/s, the default
`\"settled\"`: a 1500 px/s approach that stops on a window, or ends creeping at 125 px/s;
nothing may light while it travels, and the zone must light 130 ms after the last move, or
110 ms after it reads slow, within one refresh plus 3 ms),
picker move (the colour picker opened by Win+Shift+C), pin drag (a pin made with Ctrl+T,
dragged by its body), editor pen (a pen stroke across the picture of an editor opened from
the card, its ink's tip followed as the overlay's pen stroke's is), freeform large (slow and fast), entrance moving (Window mode opened
while the pointer moves at 125 moves/s from one of the pattern's windows into the next,
crossing during the entrance; Facet's entrance line in its log tells how its frames came),
window sweep (slow and fast), and pin zoom (Ctrl+wheel in and out). Slow is 500 px/s, fast
4000 px/s.

Pass mark per scenario: no late frame (at most one among its first two frames), latency
p95 at most two refresh intervals. Exit code 0 only if every scenario passes. Beside them
the report shows, not judged, Facet's own count of each drag's refreshes that showed no new
frame, from its swap chains' frame statistics (DXGI).

  --only <names>  only the scenarios whose names contain one of these (comma-separated,
                  `-` for a space), such as `resize,new-rect-large`
  --no-recorder   the drag scenarios with no Desktop Duplication recorder running: only
                  Facet's own numbers are shown, nothing is judged but errors; compare with
                  a run with the recorder to tell its load from the compositor's misses
  --unfocused     the pattern's main window, over every monitor, holds the foreground, so
                  every overlay opens as over a full-screen program, without the focus
                  (Facet's game rule; what earlier runs measured)
  --split         instead of the scenarios, the split probe (backlog 6, about a minute):
                  rectangle drags swept hard at 1000 moves/s, every frame read for the
                  dim's edge apart from the selection's outline; a zones sweep (not
                  judged); 24 openings read frame by frame for the capture bar over an
                  undimmed screen or a fade that steps back. Report split-<time>.md;
                  --only, --no-recorder and --unfocused do not apply
  --out <file>    the report (default smooth-<time>.md in %SNIP_RESULTS_DIR%, or
                  target\\results when it is not set)
  --dir <folder>  scratch folder for Facet's data, deleted afterwards
                  (default target\\snip-e2e-smooth)";

/// What the command line asks for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// `--help`: print the usage, build and run nothing.
    pub help: bool,
    /// Arguments handed to the harness.
    pub harness: Vec<String>,
    /// The scratch folder, if given.
    pub dir: Option<String>,
    /// `--split`: the split probe instead of the scenarios.
    pub split: bool,
}

/// Reads the arguments after `smooth`.
pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--help" | "-h" => o.help = true,
            "--split" => o.split = true,
            "--no-recorder" | "--unfocused" => o.harness.push(flag.clone()),
            "--only" | "--out" | "--dir" => {
                let value = it
                    .next()
                    .ok_or_else(|| format!("{flag} needs a value\n\n{USAGE}"))?;
                if flag == "--dir" {
                    o.dir = Some(value.clone());
                } else {
                    o.harness.extend([flag.clone(), value.clone()]);
                }
            }
            _ => return Err(format!("unknown argument {flag}\n\n{USAGE}")),
        }
    }
    if o.split
        && !o
            .harness
            .iter()
            .all(|a| a == "--out" || !a.starts_with("--"))
    {
        return Err(format!("--split takes only --out and --dir\n\n{USAGE}"));
    }
    Ok(o)
}

/// `cargo xtask smooth ...`.
pub fn smooth(cargo: &OsString, root: &std::path::Path, args: &[String]) -> Result<(), String> {
    let o = parse(args)?;
    if o.help {
        println!("{USAGE}");
        return Ok(());
    }
    let dir = o
        .dir
        .map(PathBuf::from)
        .unwrap_or_else(|| e2e::default_dir("-smooth"));
    let programs = e2e::build(cargo, root, true)?;
    let extra: Vec<OsString> = o.harness.into_iter().map(OsString::from).collect();
    let command = if o.split { "split" } else { "smooth" };
    e2e::run_harness(&programs, command, &dir, &extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_go_to_the_harness_and_the_folder_stays_here() {
        let o = parse(&args(&[
            "--only",
            "resize",
            "--no-recorder",
            "--dir",
            "D:\\x",
            "--unfocused",
            "--out",
            "a.md",
        ]));
        assert_eq!(
            o,
            Ok(Options {
                help: false,
                harness: args(&[
                    "--only",
                    "resize",
                    "--no-recorder",
                    "--unfocused",
                    "--out",
                    "a.md"
                ]),
                dir: Some("D:\\x".to_owned()),
                split: false,
            })
        );
        // The split probe hands only the report's path on.
        let o = parse(&args(&["--split", "--out", "s.md"]));
        assert!(
            o.as_ref()
                .is_ok_and(|o| o.split && o.harness == args(&["--out", "s.md"]))
        );
        assert!(parse(&args(&["--split", "--only", "resize"])).is_err());
        assert!(parse(&args(&["--only"])).is_err());
        assert!(parse(&args(&["--runs", "3"])).is_err());
        // `--help` builds nothing.
        assert!(parse(&args(&["--help"])).is_ok_and(|o| o.help));
        assert!(parse(&args(&["-h"])).is_ok_and(|o| o.help));
    }
}
