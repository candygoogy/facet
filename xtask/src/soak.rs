//! `cargo xtask soak --active|--passive --hours N [...]`: builds optimised `facet.exe`,
//! `facet-video.exe`, `facet-ui.exe`, `pattern.exe` and the harness, then runs `harness soak`.
//! `--active` takes over the screen, the keyboard and the clipboard for
//! the whole run: only when nobody uses the PC. `--passive` touches nothing; it samples the
//! user's running Facet.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::e2e;

/// The scratch folder for the active soak's Facet data and captures; deleted afterwards.
pub const DEFAULT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), r"\..\target\snip-soak");

/// What `--help` prints.
pub const USAGE: &str = "\
usage: cargo xtask soak --active|--passive --hours N [--interval-minutes M]
                        [--with-recording] [--with-ui] [--with-editor] [--out <file.csv>]
                        [--dir <folder>] [--debug] [--help]

--active   its own Facet; every M minutes (default 10) a cycle over the test pattern:
           Win+Shift+S and Esc, Win+Shift+S over a fixed zone (clipboard and saved file
           checked, the file deleted), then optionally an editor, Home and Settings, a
           10 s recording. Takes the screen, keyboard and clipboard; refuses to run while a
           facet.exe runs.
--passive  samples the user's running Facet, no input at all.
Both sample Facet once a minute and write a CSV and a summary (.md) with the verdict
(default soak-<date>-<hhmm>-<mode>.csv in %SNIP_RESULTS_DIR%, or target\\results when it
is not set).";

/// What the command line asks for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// `--help`: print the usage, build and run nothing.
    pub help: bool,
    /// A debug build instead of an optimised one.
    pub debug: bool,
    /// Arguments handed to the harness.
    pub harness: Vec<String>,
    /// The scratch folder, if given.
    pub dir: Option<String>,
}

/// Reads the arguments after `soak`.
pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let (mut active, mut passive, mut hours) = (false, false, false);
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--help" | "-h" => o.help = true,
            "--debug" => o.debug = true,
            "--active" | "--passive" | "--with-recording" | "--with-ui" | "--with-editor" => {
                active |= flag == "--active";
                passive |= flag == "--passive";
                o.harness.push(flag.clone());
            }
            "--hours" | "--interval-minutes" | "--out" | "--dir" => {
                let value = it
                    .next()
                    .ok_or_else(|| format!("{flag} needs a value\n\n{USAGE}"))?;
                match flag.as_str() {
                    "--dir" => o.dir = Some(value.clone()),
                    "--hours" => {
                        value
                            .parse::<f64>()
                            .ok()
                            .filter(|h| h.is_finite() && *h > 0.0)
                            .ok_or_else(|| format!("--hours takes a number above 0\n\n{USAGE}"))?;
                        hours = true;
                        o.harness.extend([flag.clone(), value.clone()]);
                    }
                    _ => o.harness.extend([flag.clone(), value.clone()]),
                }
            }
            _ => return Err(format!("unknown argument {flag}\n\n{USAGE}")),
        }
    }
    if !o.help && (active == passive || !hours) {
        return Err(format!(
            "give one of --active and --passive, and --hours\n\n{USAGE}"
        ));
    }
    Ok(o)
}

/// `cargo xtask soak ...`.
pub fn soak(cargo: &OsString, root: &Path, args: &[String]) -> Result<(), String> {
    let o = parse(args)?;
    if o.help {
        println!("{USAGE}");
        return Ok(());
    }
    let programs = e2e::build(cargo, root, !o.debug)?;
    let dir = PathBuf::from(o.dir.as_deref().unwrap_or(DEFAULT_DIR));
    let extra: Vec<OsString> = o.harness.iter().map(OsString::from).collect();
    e2e::run_harness(&programs, "soak", &dir, &extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn soak_options_reach_the_harness() {
        let o = parse(&args(&[
            "--active",
            "--hours",
            "0.25",
            "--interval-minutes",
            "2",
            "--with-recording",
            "--with-ui",
            "--dir",
            "D:\\x",
        ]))
        .unwrap();
        assert_eq!(
            o.harness,
            args(&[
                "--active",
                "--hours",
                "0.25",
                "--interval-minutes",
                "2",
                "--with-recording",
                "--with-ui"
            ])
        );
        assert_eq!(o.dir.as_deref(), Some("D:\\x"));
        assert!(!o.debug);
        assert!(parse(&args(&["--passive", "--hours", "72"])).is_ok());
        // One mode, and a length.
        assert!(parse(&args(&["--hours", "1"])).is_err());
        assert!(parse(&args(&["--active", "--passive", "--hours", "1"])).is_err());
        assert!(parse(&args(&["--active"])).is_err());
        assert!(parse(&args(&["--active", "--hours", "0"])).is_err());
        assert!(parse(&args(&["--active", "--hours", "inf"])).is_err());
        assert!(parse(&args(&["--active", "--hours", "NaN"])).is_err());
        assert!(parse(&args(&["--active", "--hours", "1", "--seconds", "3"])).is_err());
        assert!(parse(&args(&["--help"])).unwrap().help);
    }
}
