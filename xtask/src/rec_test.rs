//! `cargo xtask rec-test [--seconds 120] [--out <file>] [--dir <folder>]`: builds optimised
//! `facet.exe`, `facet-video.exe`, `pattern.exe` and the harness, then runs `harness
//! rec-test` which records the animated test pattern and reads each clip
//! back against the recording targets. The harness does the measuring; this crate gains no media code.
//!
//! It takes over the screen, the keyboard, the mouse and the speakers (the pattern's tone)
//! for about `4 × seconds + 40` seconds: run it only when nobody uses the PC. Its numbers
//! count only when the user starts it from their own terminal (the result's header says
//! `provisional` otherwise).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::e2e;

/// The scratch folder for Facet's data and the clips, inside the workspace's `target`
/// folder; deleted afterwards.
pub const DEFAULT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), r"\..\target\snip-video");

/// What `--help` prints.
pub const USAGE: &str = "\
usage: cargo xtask rec-test [--seconds N] [--countdown-runs N] [--out <file>] [--dir <folder>]
                            [--help]

Records Facet's animated test pattern and reads each clip back: the primary monitor full
screen at 60 and at 30 frames a second, a 1920x1080 zone at 60, and a kill test (the
recording helper ended at second 20 of a 30 s recording). Prints each clip's report, the
dropped frames, the remux time and PASS or FAIL against the recording targets (dropped under 1 % full
screen and under 0.1 % for the zone, sound and picture at most 40 ms apart; the kill test's
clip opens and holds at least 18 s and Facet still opens the overlay). The microphone is
never recorded; the pattern plays a tone through the speakers. Takes the screen, keyboard
and mouse; refuses to run while a facet.exe runs. Clips are deleted afterwards.

  --seconds N     how long each of the first three recordings lasts (default 120)
  --countdown-runs N
                  instead of the cases above: N recordings of 2 s with the 3-2-1
                  countdown, each from a cold helper, printing each countdown's
                  longest_gap_ms, longest_gap_at_ms and slow turn lines; Facet's logs
                  stay in <dir>\\data\\logs
  --out <file>    the results (default stage-5-rec-<yyyymmdd-hhmm>.txt in
                  %SNIP_RESULTS_DIR%, or target\\results when it is not set)
  --dir <folder>  scratch folder for Facet's data and the clips, deleted afterwards
                  (default target\\snip-video)";

/// What the command line asks for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// `--help`: print the usage, build and run nothing.
    pub help: bool,
    /// Arguments handed to the harness.
    pub harness: Vec<String>,
    /// The scratch folder, if given.
    pub dir: Option<String>,
}

/// Reads the arguments after `rec-test`.
pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--help" | "-h" => o.help = true,
            "--seconds" | "--countdown-runs" | "--out" | "--dir" => {
                let value = it
                    .next()
                    .ok_or_else(|| format!("{flag} needs a value\n\n{USAGE}"))?;
                match flag.as_str() {
                    "--dir" => o.dir = Some(value.clone()),
                    "--seconds" | "--countdown-runs" => {
                        value
                            .parse::<u32>()
                            .ok()
                            .filter(|&s| s >= 1)
                            .ok_or_else(|| {
                                format!("{flag} takes a whole number from 1\n\n{USAGE}")
                            })?;
                        o.harness.extend([flag.clone(), value.clone()]);
                    }
                    _ => o.harness.extend([flag.clone(), value.clone()]),
                }
            }
            _ => return Err(format!("unknown argument {flag}\n\n{USAGE}")),
        }
    }
    Ok(o)
}

/// `cargo xtask rec-test ...`.
pub fn rec_test(cargo: &OsString, root: &Path, args: &[String]) -> Result<(), String> {
    let o = parse(args)?;
    if o.help {
        println!("{USAGE}");
        return Ok(());
    }
    let dir = PathBuf::from(o.dir.as_deref().unwrap_or(DEFAULT_DIR));
    let programs = e2e::build(cargo, root, true)?;
    let extra: Vec<OsString> = o.harness.into_iter().map(OsString::from).collect();
    e2e::run_harness(&programs, "rec-test", &dir, &extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn seconds_and_out_go_to_the_harness_and_the_folder_stays_here() {
        assert_eq!(parse(&[]), Ok(Options::default()));
        assert_eq!(
            parse(&args(&[
                "--seconds",
                "10",
                "--dir",
                "D:\\x",
                "--out",
                "r.txt"
            ])),
            Ok(Options {
                help: false,
                harness: args(&["--seconds", "10", "--out", "r.txt"]),
                dir: Some("D:\\x".to_owned()),
            })
        );
        assert!(parse(&args(&["--seconds"])).is_err());
        assert!(parse(&args(&["--seconds", "0"])).is_err());
        assert!(parse(&args(&["--seconds", "ten"])).is_err());
        assert!(parse(&args(&["--runs", "3"])).is_err());
        assert_eq!(
            parse(&args(&["--countdown-runs", "5"])).map(|o| o.harness),
            Ok(args(&["--countdown-runs", "5"]))
        );
        assert!(parse(&args(&["--countdown-runs", "0"])).is_err());
        // `--help` builds nothing.
        assert!(parse(&args(&["--help"])).is_ok_and(|o| o.help));
        assert!(parse(&args(&["-h"])).is_ok_and(|o| o.help));
    }
}
