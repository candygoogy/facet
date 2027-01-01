//! `cargo xtask e2e [--debug] [--unfocused] [--only <groups>] [--dir <folder>] [--build-only]`: builds `facet.exe`,
//! `facet-video.exe` (the recording helper, beside it), `facet-ui.exe` (the windows helper,
//! beside it too), `pattern.exe` and the harness,
//! optimised as `cargo xtask bench` and `cargo xtask smooth` build them (`--debug`: a debug
//! build instead), then runs the end-to-end cases.
//!
//! The optimised build is the shipped one: the three programs are built exactly as
//! `installer/build.ps1` builds them (its flags, [`shipped_rustflags`], its invocations,
//! [`SHIPPED_INVOCATIONS`], into `target\crt-static`), so every bench and smoothness number
//! comes from the binary users install, with one difference: the tools turn the programs'
//! `test-hooks` feature on (the harness points them at its data folder, its frame trace...),
//! which the installer leaves off. The harness and `pattern.exe` are built after them,
//! in an invocation of their own, so `snip-e2e`'s features never reach the programs. Every
//! overlay opens focused, as in real use, and a case fails if one does not; `--unfocused` has
//! every overlay open as over a full-screen program, without the focus. It takes over the screen,
//! the keyboard and the clipboard for about a minute: run it only when nobody uses the PC.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The scratch folder for settings, journal, logs and captures; deleted afterwards. Inside the
/// workspace's `target` folder. Clip paths must not contain a parent component.
pub fn default_dir(suffix: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .with_file_name("target")
        .join(format!("snip-e2e{suffix}"))
}

pub(super) struct Harness {
    pub(super) command: &'static str,
    pub(super) suffix: &'static str,
    pub(super) usage: &'static str,
    pub(super) switches: &'static [&'static str],
    pub(super) values: &'static [&'static str],
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Options {
    pub(super) help: bool,
    pub(super) debug: bool,
    pub(super) split: bool,
    pub(super) harness: Vec<String>,
    pub(super) dir: Option<String>,
}

impl Harness {
    pub(super) fn parse(&self, args: &[String]) -> Result<Options, String> {
        let usage = self.usage;
        let mut o = Options::default();
        let (mut active, mut passive, mut hours) = (false, false, false);
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            match flag.as_str() {
                "--help" | "-h" => o.help = true,
                s if self.switches.contains(&s) => match s {
                    "--debug" => o.debug = true,
                    "--split" => o.split = true,
                    _ => {
                        active |= s == "--active";
                        passive |= s == "--passive";
                        o.harness.push(flag.clone());
                    }
                },
                s if matches!(s, "--dir" | "--out") || self.values.contains(&s) => {
                    let value = it
                        .next()
                        .ok_or_else(|| format!("{flag} needs a value\n\n{usage}"))?;
                    match s {
                        "--dir" => {
                            o.dir = Some(value.clone());
                            continue;
                        }
                        "--hours" => {
                            value
                                .parse::<f64>()
                                .ok()
                                .filter(|h| h.is_finite() && *h > 0.0)
                                .ok_or_else(|| {
                                    format!("--hours takes a number above 0\n\n{usage}")
                                })?;
                            hours = true;
                        }
                        "--seconds" | "--countdown-runs" => {
                            value
                                .parse::<u32>()
                                .ok()
                                .filter(|&s| s >= 1)
                                .ok_or_else(|| {
                                    format!("{flag} takes a whole number from 1\n\n{usage}")
                                })?;
                        }
                        _ => {}
                    }
                    o.harness.extend([flag.clone(), value.clone()]);
                }
                _ => return Err(format!("unknown argument {flag}\n\n{usage}")),
            }
        }
        if self.command == "soak" && !o.help && (active == passive || !hours) {
            return Err(format!(
                "give one of --active and --passive, and --hours\n\n{usage}"
            ));
        }
        if o.split
            && !o
                .harness
                .iter()
                .all(|a| a == "--out" || !a.starts_with("--"))
        {
            return Err(format!("--split takes only --out and --dir\n\n{usage}"));
        }
        Ok(o)
    }

    pub(super) fn run(&self, cargo: &OsString, root: &Path, args: &[String]) -> Result<(), String> {
        let o = self.parse(args)?;
        if o.help {
            println!("{}", self.usage);
            return Ok(());
        }
        let dir = o
            .dir
            .map_or_else(|| default_dir(self.suffix), PathBuf::from);
        let programs = build(cargo, root, !o.debug)?;
        let extra: Vec<OsString> = o.harness.into_iter().map(OsString::from).collect();
        let command = if o.split { "split" } else { self.command };
        run_harness(&programs, command, &dir, &extra)
    }
}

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
const SHIPPED_INVOCATIONS: &[&[&str]] =
    &[&["snip-core", "snip-video"], &["snip-ui"], &["snip-update"]];

/// The installer's release flags (`installer/build.ps1`): the C runtime linked in, local
/// paths remapped, line-table debug info kept for the PDBs, deterministic link. Keep the two
/// lists the same: `shipped_flags_match_the_installer` checks the fixed ones.
pub fn shipped_rustflags(root: &Path, cargo_home: &Path, sysroot: &Path) -> Vec<String> {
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
        format!(
            "--remap-path-prefix={}\\lib\\rustlib\\src\\rust=/rustc/src",
            windows_path(sysroot)
        ),
    ]
}

/// `p` with backslashes, as PowerShell's `Split-Path` hands it to the installer's remaps.
fn windows_path(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\")
}

/// The toolchain's folder, as the installer finds it: `rustc --print sysroot`, run in the
/// repository so that its `rust-toolchain.toml` counts.
fn sysroot(root: &Path) -> Result<PathBuf, String> {
    let out = Command::new("rustc")
        .args(["--print", "sysroot"])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run `rustc --print sysroot`: {e}"))?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || path.is_empty() {
        return Err(format!(
            "`rustc --print sysroot` exited with {}",
            out.status
        ));
    }
    Ok(PathBuf::from(path))
}

/// Cargo's home, as the installer finds it: `CARGO_HOME`, else `%USERPROFILE%\.cargo`.
fn cargo_home() -> PathBuf {
    std::env::var_os("CARGO_HOME").map_or_else(
        || PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()).join(".cargo"),
        PathBuf::from,
    )
}

/// Runs `cargo args` in `root`, with `flags` as the only RUSTFLAGS when given.
pub(super) fn run_build(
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

/// The `--features` value that turns the `test-hooks` feature of every package of the
/// invocation on. Unqualified on purpose: each of these packages has a dev-dependency on
/// itself (for its tests), so `snip-core/test-hooks` names that dev-dependency's feature,
/// which a build leaves inactive, and the programs came out without the hooks.
const TEST_HOOKS: &str = "test-hooks";

/// The arguments of one optimised build of `packages` into `target_dir`, with their
/// `test-hooks` feature when `hooks`.
fn release_args(target_dir: &str, packages: &[&str], hooks: bool) -> Vec<String> {
    let mut args: Vec<String> = ["build", "--release", "--locked", "--target-dir", target_dir]
        .map(str::to_owned)
        .to_vec();
    for p in packages {
        args.extend(["-p".to_owned(), (*p).to_owned()]);
    }
    if hooks {
        args.extend(["--features".to_owned(), TEST_HOOKS.to_owned()]);
    }
    args
}

/// The text recognition models: `facet.exe` reads them from its own folder.
pub const MODELS: [&str; 2] = ["text-find.onnx", "text-read.onnx"];

/// Puts the models beside the programs in `dir`, as the installer does.
fn copy_models(root: &Path, dir: &Path) -> Result<(), String> {
    for name in MODELS {
        let to = dir.join(name);
        std::fs::copy(root.join("crates/snip-ocr/models").join(name), &to)
            .map_err(|e| format!("cannot write {}: {e}", to.display()))?;
    }
    Ok(())
}

/// Checks that the models in `dir` are the repository's, byte for byte: Facet reads no others
/// and would silently go without them.
pub fn verify_models(root: &Path, dir: &Path) -> Result<(), String> {
    for name in MODELS {
        let read = |path: PathBuf| {
            std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))
        };
        if read(dir.join(name))? != read(root.join("crates/snip-ocr/models").join(name))? {
            return Err(format!(
                "{name} in {} is not the repository's",
                dir.display()
            ));
        }
    }
    Ok(())
}

pub(super) fn target_dir(root: &Path) -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from)
}

/// Builds the three shipped programs as the installer does (see the module's note) into
/// `target\crt-static`, with their `test-hooks` feature when `hooks` (the tools) or without
/// it (as shipped, for `cargo xtask check`'s scan); returns the folder they are in.
pub fn build_shipped(cargo: &OsString, root: &Path, hooks: bool) -> Result<PathBuf, String> {
    let dir = target_dir(root).join("crt-static");
    let dir_arg = dir.to_string_lossy().into_owned();
    let flags = shipped_rustflags(root, &cargo_home(), &sysroot(root)?);
    for packages in SHIPPED_INVOCATIONS {
        if hooks && packages.contains(&"snip-update") {
            continue; // The offline test harness never starts or needs an updater.
        }
        let args = release_args(&dir_arg, packages, hooks);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run_build(cargo, root, &args, Some(&flags))?;
    }
    let dir = dir.join("release");
    copy_models(root, &dir)?;
    Ok(dir)
}

/// Checks that the loaded program `bytes` (at `path`) were built with the test hooks
/// (`hooks`) or without them, by [`xtask::shipped::has_hooks_marker`].
pub fn verify_hooks_bytes(path: &Path, bytes: &[u8], hooks: bool) -> Result<(), String> {
    match (xtask::shipped::has_hooks_marker(bytes), hooks) {
        (true, true) | (false, false) => Ok(()),
        (false, true) => Err(format!(
            "{} was built without the test hooks: a test copy would ignore \
             SNIP_DATA_DIR and use the user's own data folder; not started",
            path.display()
        )),
        (true, false) => Err(format!(
            "{} holds the test hooks, which the shipped program must not",
            path.display()
        )),
    }
}

/// Checks that the three programs in `dir` were built with the test hooks (`hooks`) or
/// without them, by [`xtask::shipped::has_hooks_marker`].
pub fn verify_hooks(dir: &Path, hooks: bool) -> Result<(), String> {
    for program in xtask::shipped::PROGRAMS {
        let path = dir.join(program);
        let bytes =
            std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        verify_hooks_bytes(&path, &bytes, hooks)?;
    }
    Ok(())
}

/// Builds the programs a run needs and returns them; the recording helper and the windows
/// helper land beside `facet.exe`, where Core starts them. Optimised (`release`): the
/// shipped build of the three programs, then the harness, both into `target\crt-static`
/// (see the module's note). Otherwise a debug build of the three programs, then one of the
/// harness. The programs have their `test-hooks` feature either way, checked before anything
/// runs ([`verify_hooks`]); the harness is built on its own so that its packages, which
/// have no such feature, never meet `--features`.
pub fn build(cargo: &OsString, root: &Path, release: bool) -> Result<Programs, String> {
    let target = if release {
        let dir = build_shipped(cargo, root, true)?;
        let flags = shipped_rustflags(root, &cargo_home(), &sysroot(root)?);
        let target_dir = target_dir(root).join("crt-static");
        let args = release_args(&target_dir.to_string_lossy(), &["snip-e2e"], false);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run_build(cargo, root, &args, Some(&flags))?;
        dir
    } else {
        let mut args = vec!["build"];
        for p in SHIPPED {
            args.extend(["-p", p]);
        }
        args.extend(["--features", TEST_HOOKS]);
        run_build(cargo, root, &args, None)?;
        run_build(cargo, root, &["build", "-p", "snip-e2e"], None)?;
        let dir = target_dir(root).join("debug");
        copy_models(root, &dir)?;
        dir
    };
    verify_hooks(&target, true)?;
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

const USAGE: &str = "usage: cargo xtask e2e [--debug] [--unfocused] [--only <groups>] [--dir <folder>] [--build-only]\n\
    Pass zones, pointer, window, file, editor, pin or reading to --only, separated by commas.";

/// What the command line asks for: the scratch folder, whether to build optimised, and
/// the arguments handed to the harness (`--unfocused`, `--only <group>`).
fn parse(args: &[String]) -> Result<(PathBuf, bool, Vec<OsString>), String> {
    let (mut dir, mut release, mut extra) = (default_dir(""), true, Vec::new());
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--debug" => release = false,
            "--unfocused" => extra.push(OsString::from(flag)),
            "--only" => {
                let groups = it.next().ok_or(USAGE)?;
                // Match the harness. An empty selection would run the full suite.
                let mut names = groups
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .peekable();
                if names.peek().is_none()
                    || !names.all(|name| {
                        matches!(
                            name,
                            "zones" | "pointer" | "window" | "file" | "editor" | "pin" | "reading"
                        )
                    })
                {
                    return Err(USAGE.to_owned());
                }
                extra.extend([OsString::from(flag), OsString::from(groups)]);
            }
            "--dir" => dir = PathBuf::from(it.next().ok_or(USAGE)?),
            _ => return Err(USAGE.to_owned()),
        }
    }
    Ok((dir, release, extra))
}

/// `cargo xtask e2e [--debug] [--unfocused] [--only <groups>] [--dir <folder>]`.
pub fn e2e(cargo: &OsString, root: &Path, args: &[String]) -> Result<(), String> {
    // `--build-only`: build the programs and print their folder, for a run elsewhere (a
    // virtual machine or a hosted runner) where the harness is started by hand.
    let build_only = args.iter().any(|a| a == "--build-only");
    let args: Vec<String> = args
        .iter()
        .filter(|a| *a != "--build-only")
        .cloned()
        .collect();
    let (dir, release, extra) = parse(&args)?;
    let programs = build(cargo, root, release)?;
    if build_only {
        let folder = programs.snip.parent().unwrap_or(Path::new("."));
        println!("{}", folder.display());
        return Ok(());
    }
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
        let flags = shipped_rustflags(
            Path::new("D:/w/facet"),
            Path::new("C:\\cargo"),
            Path::new("C:/rust/1.x"),
        );
        assert_eq!(flags[2], "--remap-path-prefix=D:\\w\\facet=/facet");
        assert_eq!(flags[3], "--remap-path-prefix=C:\\cargo=/cargo");
        assert_eq!(
            flags[12],
            "--remap-path-prefix=C:\\rust\\1.x\\lib\\rustlib\\src\\rust=/rustc/src"
        );
        assert!(script.contains("\"--remap-path-prefix=$librarySource=/rustc/src\""));
        assert!(script.contains("'\\lib\\rustlib\\src\\rust'"));
        // Every fixed flag is in the installer's list, quoted as PowerShell writes it.
        for f in flags.iter().filter(|f| !f.starts_with("--remap")) {
            assert!(
                script.contains(&format!("'{f}'")),
                "{f} is not in build.ps1"
            );
        }
        assert_eq!(flags.len(), 13);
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
        let mut expected = SHIPPED.to_vec();
        expected.push("snip-update");
        expected.sort_unstable();
        assert_eq!(built, expected, "every program built once");
        // As the installer builds them: no test hooks.
        assert_eq!(
            release_args("t", SHIPPED_INVOCATIONS[0], false),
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
        assert!(
            !script.contains("test-hooks"),
            "the installer turns no test hook on"
        );
        // The tools' build: the same, with each program's test hooks.
        assert_eq!(
            release_args("t", SHIPPED_INVOCATIONS[0], true)[9..],
            ["--features", "test-hooks"]
        );
    }

    #[test]
    fn a_group_can_run_alone_with_or_without_focus() {
        for flags in [
            &["--only", "zones"][..],
            &["--only", "pointer"],
            &["--only", "window"],
            &["--only", "file"],
            &["--only", "editor"],
            &["--only", "pin"],
            &["--only", "reading"],
            &["--only", "editor,pin,reading"],
            &["--only", " editor, , reading "],
            &["--unfocused", "--only", "zones"],
            &["--unfocused", "--only", "window,file"],
        ] {
            let (_, _, extra) = parse(&args(flags)).unwrap();
            assert_eq!(extra, flags);
        }
        assert!(parse(&args(&["--only"])).is_err());
        for bad in ["other", "", " , ", "editor,other"] {
            assert!(parse(&args(&["--only", bad])).is_err(), "{bad:?}");
        }
    }

    /// Facet refuses to record into a folder whose path goes up, so no tool may use one.
    #[test]
    fn default_recordings_path_has_no_parent_component() {
        let (dir, _, _) = parse(&[]).unwrap();
        assert_eq!(
            dir,
            crate::workspace_root().unwrap().join(r"target\snip-e2e")
        );
    }

    #[test]
    fn release_unless_debug_is_asked() {
        assert_eq!(parse(&[]), Ok((default_dir(""), true, Vec::new())));
        assert_eq!(
            parse(&args(&["--dir", "D:\\x", "--debug"])),
            Ok((PathBuf::from("D:\\x"), false, Vec::new()))
        );
        assert_eq!(
            parse(&args(&["--unfocused"])),
            Ok((default_dir(""), true, vec![OsString::from("--unfocused")]))
        );
        assert!(parse(&args(&["--dir"])).is_err());
        assert!(parse(&args(&["--release"])).is_err());
    }
}
