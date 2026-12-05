//! `cargo xtask e2e [--debug] [--unfocused] [--dir <folder>]`: builds `facet.exe`,
//! `facet-video.exe` (the recording helper, beside it), `facet-ui.exe` (the windows helper,
//! beside it too), `pattern.exe` and the harness,
//! optimised as `cargo xtask bench` and `cargo xtask smooth` build them (`--debug`: a debug
//! build instead), then runs the end-to-end cases. Every overlay opens
//! focused, as in real use, and a case fails if one does not; `--unfocused` has every
//! overlay open as over a full-screen program, without the focus. It takes over the screen,
//! the keyboard and the clipboard for about a minute: run it only when nobody uses the PC.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The scratch folder for settings, journal, logs and captures; deleted afterwards. Inside the
/// workspace's `target` folder.
pub const DEFAULT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), r"\..\target\snip-e2e");

/// The three programs a run needs.
pub struct Programs {
    pub snip: PathBuf,
    pub pattern: PathBuf,
    pub harness: PathBuf,
}

/// Builds `snip-core`, `snip-video`, `snip-ui` and `snip-e2e` (optimised when `release`)
/// and returns their programs; the recording helper and the windows helper land beside
/// `facet.exe`, where Core starts them.
pub fn build(cargo: &OsString, root: &Path, release: bool) -> Result<Programs, String> {
    let mut args = vec![
        "build",
        "-p",
        "snip-core",
        "-p",
        "snip-video",
        "-p",
        "snip-ui",
        "-p",
        "snip-e2e",
    ];
    if release {
        args.push("--release");
    }
    let status = Command::new(cargo)
        .args(&args)
        .current_dir(root)
        .status()
        .map_err(|e| format!("cannot run `cargo {}`: {e}", args.join(" ")))?;
    if !status.success() {
        return Err(format!("`cargo {}` exited with {status}", args.join(" ")));
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"))
        .join(if release { "release" } else { "debug" });
    Ok(Programs {
        snip: target.join("facet.exe"),
        pattern: target.join("pattern.exe"),
        harness: target.join("harness.exe"),
    })
}

/// Runs the harness with `command` and the common arguments, then `extra`.
pub fn run_harness(
    p: &Programs,
    command: &str,
    dir: &Path,
    extra: &[OsString],
) -> Result<(), String> {
    let status = Command::new(&p.harness)
        .arg(command)
        .arg("--snip")
        .arg(&p.snip)
        .arg("--pattern")
        .arg(&p.pattern)
        .arg("--dir")
        .arg(dir)
        .args(extra)
        .status()
        .map_err(|e| format!("cannot run {}: {e}", p.harness.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("the harness exited with {status}"))
    }
}

const USAGE: &str = "usage: cargo xtask e2e [--debug] [--unfocused] [--dir <folder>]";

/// What the command line asks for: the scratch folder, whether to build optimised, and
/// the arguments handed to the harness (`--unfocused`).
fn parse(args: &[String]) -> Result<(PathBuf, bool, Vec<OsString>), String> {
    let (mut dir, mut release, mut extra) = (PathBuf::from(DEFAULT_DIR), true, Vec::new());
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--debug" => release = false,
            "--unfocused" => extra.push(OsString::from(flag)),
            "--dir" => dir = PathBuf::from(it.next().ok_or(USAGE)?),
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok((dir, release, extra))
}

/// `cargo xtask e2e [--debug] [--unfocused] [--dir <folder>]`.
pub fn e2e(cargo: &OsString, root: &Path, args: &[String]) -> Result<(), String> {
    let (dir, release, extra) = parse(args)?;
    let programs = build(cargo, root, release)?;
    run_harness(&programs, "e2e", &dir, &extra)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn release_unless_debug_is_asked() {
        assert_eq!(
            parse(&[]),
            Ok((PathBuf::from(DEFAULT_DIR), true, Vec::new()))
        );
        assert_eq!(
            parse(&args(&["--dir", "D:\\x", "--debug"])),
            Ok((PathBuf::from("D:\\x"), false, Vec::new()))
        );
        assert_eq!(
            parse(&args(&["--unfocused"])),
            Ok((
                PathBuf::from(DEFAULT_DIR),
                true,
                vec![OsString::from("--unfocused")]
            ))
        );
        assert!(parse(&args(&["--dir"])).is_err());
        assert!(parse(&args(&["--release"])).is_err());
    }
}
