//! `cargo xtask e2e [--debug] [--unfocused] [--dir <folder>]`: builds `facet.exe`,
//! `facet-video.exe` (the recording helper, beside it), `facet-ui.exe` (the windows helper,
//! beside it too), `pattern.exe` and the harness,
//! optimised as `cargo xtask bench` and `cargo xtask smooth` build them (`--debug`: a debug
//! build instead), then runs the end-to-end cases.
//!
//! The optimised build is the shipped one: the three programs are built exactly as
//! `installer/build.ps1` builds them (its flags, [`shipped_rustflags`], its invocations,
//! [`SHIPPED_INVOCATIONS`], into `target\crt-static`), so every bench and smoothness number
//! comes from the binary users install. The harness and `pattern.exe` are built after them,
//! in an invocation of their own, so `snip-e2e`'s features never reach the programs. Every
//! overlay opens focused, as in real use, and a case fails if one does not; `--unfocused` has
//! every overlay open as over a full-screen program, without the focus. It takes over the screen,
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

/// The packages of the shipped programs: Core, the windows helper and the recording helper.
const SHIPPED: &[&str] = &["snip-core", "snip-ui", "snip-video"];

/// The shipped programs' cargo invocations, as `installer/build.ps1` makes them: cargo
/// unifies features across the packages of one invocation, so the windows helper (GPUI)
/// builds on its own and none of GPUI's features reach Core or the recording helper.
const SHIPPED_INVOCATIONS: &[&[&str]] = &[&["snip-core", "snip-video"], &["snip-ui"]];

/// The installer's release flags (`installer/build.ps1`): the C runtime linked in, local
/// paths remapped, line-table debug info kept for the PDBs, deterministic link. Keep the two
/// lists the same: `shipped_flags_match_the_installer` checks the fixed ones.
pub fn shipped_rustflags(root: &Path, cargo_home: &Path) -> Vec<String> {
    vec![
        "-C".to_owned(),
        "target-feature=+crt-static".to_owned(),
        format!("--remap-path-prefix={}=/facet", windows_path(root)),
        format!("--remap-path-prefix={}=/cargo", windows_path(cargo_home)),
        "-C".to_owned(),
        "debuginfo=line-tables-only".to_owned(),
        "-C".to_owned(),
        "strip=none".to_owned(),
        "-C".to_owned(),
        "link-arg=/Brepro".to_owned(),
        "-C".to_owned(),
        "link-arg=/PDBALTPATH:%_PDB%".to_owned(),
    ]
}

/// `p` with backslashes, as PowerShell's `Split-Path` hands it to the installer's remaps.
fn windows_path(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\")
}

/// Cargo's home, as the installer finds it: `CARGO_HOME`, else `%USERPROFILE%\.cargo`.
fn cargo_home() -> PathBuf {
    std::env::var_os("CARGO_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".cargo"),
        PathBuf::from,
    )
}

/// Runs `cargo args` in `root`, with `flags` as the only RUSTFLAGS when given.
fn run_build(
    cargo: &OsString,
    root: &Path,
    args: &[&str],
    flags: Option<&[String]>,
) -> Result<(), String> {
    let mut command = Command::new(cargo);
    command.args(args).current_dir(root);
    if let Some(flags) = flags {
        // The encoded form takes flags with spaces in them (a path); it wins over RUSTFLAGS,
        // which is cleared anyway so nothing of the caller's is added.
        command
            .env("CARGO_ENCODED_RUSTFLAGS", flags.join("\u{1f}"))
            .env_remove("RUSTFLAGS");
    }
    let status = command
        .status()
        .map_err(|e| format!("cannot run `cargo {}`: {e}", args.join(" ")))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`cargo {}` exited with {status}", args.join(" ")))
    }
}

/// The arguments of one optimised build of `packages` into `target_dir`.
fn release_args<'a>(target_dir: &'a str, packages: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["build", "--release", "--locked", "--target-dir", target_dir];
    for p in packages {
        args.extend(["-p", p]);
    }
    args
}

/// Builds the programs a run needs and returns them; the recording helper and the windows
/// helper land beside `facet.exe`, where Core starts them. Optimised (`release`): the
/// shipped build of the three programs, then the harness, both into `target\crt-static`
/// (see the module's note). Otherwise one debug build of all four packages.
pub fn build(cargo: &OsString, root: &Path, release: bool) -> Result<Programs, String> {
    let target = if release {
        let dir = root.join("target").join("crt-static");
        let dir_arg = dir.to_string_lossy().into_owned();
        let flags = shipped_rustflags(root, &cargo_home());
        for packages in SHIPPED_INVOCATIONS {
            run_build(cargo, root, &release_args(&dir_arg, packages), Some(&flags))?;
        }
        run_build(
            cargo,
            root,
            &release_args(&dir_arg, &["snip-e2e"]),
            Some(&flags),
        )?;
        dir.join("release")
    } else {
        let mut args = vec!["build"];
        for p in SHIPPED.iter().chain(&["snip-e2e"]) {
            args.extend(["-p", p]);
        }
        run_build(cargo, root, &args, None)?;
        std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target"))
            .join("debug")
    };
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
    fn shipped_flags_match_the_installer() {
        let script = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../installer/build.ps1"),
        )
        .unwrap();
        let flags = shipped_rustflags(Path::new("D:/w/facet"), Path::new("C:\\cargo"));
        assert_eq!(flags[2], "--remap-path-prefix=D:\\w\\facet=/facet");
        assert_eq!(flags[3], "--remap-path-prefix=C:\\cargo=/cargo");
        // Every fixed flag is in the installer's list, quoted as PowerShell writes it.
        for f in flags.iter().filter(|f| !f.starts_with("--remap")) {
            assert!(
                script.contains(&format!("'{f}'")),
                "{f} is not in build.ps1"
            );
        }
        assert_eq!(flags.len(), 12);
        for p in SHIPPED {
            assert!(
                script.contains(&format!("Crate = '{p}'")),
                "{p} is not shipped"
            );
        }
        // The encoded variable is the one cargo reads.
        assert!(script.contains("CARGO_ENCODED_RUSTFLAGS"));
        // The same invocations, written as the installer's list.
        let groups: Vec<String> = SHIPPED_INVOCATIONS
            .iter()
            .map(|g| {
                let quoted: Vec<String> = g.iter().map(|p| format!("'{p}'")).collect();
                format!("@({})", quoted.join(", "))
            })
            .collect();
        let invocations = format!("$invocations = @({})", groups.join(", "));
        assert!(
            script.contains(&invocations),
            "{invocations} is not in build.ps1"
        );
        let mut built: Vec<&str> = SHIPPED_INVOCATIONS.concat();
        built.sort_unstable();
        assert_eq!(built, SHIPPED, "every program built once");
        assert_eq!(
            release_args("t", SHIPPED_INVOCATIONS[0]),
            [
                "build",
                "--release",
                "--locked",
                "--target-dir",
                "t",
                "-p",
                "snip-core",
                "-p",
                "snip-video"
            ]
        );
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
