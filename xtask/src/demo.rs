//! `cargo xtask demo [--only <take,...>] [--out <folder>] [--dir <folder>]`: builds
//! optimised programs as `cargo xtask e2e` does and films the README's takes over the demo
//! backdrop (`harness demo`, which documents them).
//!
//! It takes over the screen, the keyboard and the mouse for about ten minutes: run it only
//! when nobody uses the PC. Any real key, click or mouse move ends it.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::e2e;

/// What `--help` prints.
pub const USAGE: &str = "\
usage: cargo xtask demo [--only <take,...>] [--out <folder>] [--dir <folder>] [--help]

Films Facet at work for the README over a demo backdrop of its own that covers every
monitor (`pattern.exe --demo`): an MP4 and a GIF (800 px wide, 24 fps, under 6 MB where
it can) per take, and PNG stills of Home, Settings, the editor, the clip window and the Text
extractor's glow. Facet runs from a scratch folder with SNIP_DEMO_SHOW_CHROME=1 (its own
windows stay capturable); the folder is deleted afterwards. Takes over the screen, keyboard
and mouse for about ten minutes; any real key, click or mouse move stops it, as does
Ctrl+C. Refuses to run while Facet runs.

Takes, in order: hero (Win+Shift+S, an arrow, Enter), record (Win+Shift+R, the Start bar,
a short recording, the clip window), clip (trim handles, Create GIF), editor (two arrows,
a highlight, a crop), settings (Home, into Settings and back), extractor (Win+Shift+T over
a paragraph).

  --only <takes>  only these takes (comma-separated), such as `hero,extractor`
  --out <folder>  where the files go (default demo-<date> in %SNIP_DEMO_DIR%, or
                  target\\demo when it is not set); files of the same name are replaced
  --dir <folder>  scratch folder for Facet's data, deleted afterwards
                  (default target\\snip-e2e-demo)";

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

/// Reads the arguments after `demo`.
pub fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--help" | "-h" => o.help = true,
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
    Ok(o)
}

/// `cargo xtask demo ...`.
pub fn demo(cargo: &OsString, root: &std::path::Path, args: &[String]) -> Result<(), String> {
    let o = parse(args)?;
    if o.help {
        println!("{USAGE}");
        return Ok(());
    }
    let dir = o
        .dir
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("{}-demo", e2e::DEFAULT_DIR)));
    // Facet takes only absolute folders in its settings (a relative one is refused, and the
    // recording with it).
    let dir = std::path::absolute(&dir).map_err(|e| format!("--dir {}: {e}", dir.display()))?;
    let programs = e2e::build(cargo, root, true)?;
    let extra: Vec<OsString> = o.harness.into_iter().map(OsString::from).collect();
    e2e::run_harness(&programs, "demo", &dir, &extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_go_to_the_harness_and_the_folder_stays_here() {
        assert_eq!(
            parse(&args(&[
                "--only",
                "hero,clip",
                "--dir",
                "D:/x",
                "--out",
                "D:/y"
            ])),
            Ok(Options {
                help: false,
                harness: args(&["--only", "hero,clip", "--out", "D:/y"]),
                dir: Some("D:/x".to_owned()),
            })
        );
        assert!(parse(&args(&["--only"])).is_err());
        assert!(parse(&args(&["--unfocused"])).is_err());
        assert!(parse(&args(&["--help"])).is_ok_and(|o| o.help));
    }
}
