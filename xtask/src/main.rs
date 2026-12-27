//! `cargo xtask`: project automation.
//!
//! `cargo xtask check` runs the formatter check, the lints (the workspace's every target,
//! then the shipped programs without their tests' `test-hooks` feature), the tests, the
//! licence check, the boundary check, the local-path check, the tools' build check (built
//! as `cargo xtask e2e` builds them, the programs hold the test hooks' marker) and the
//! shipped-programs check (`shipped.rs`: built as the installer builds them, they hold
//! neither that marker nor any developer or test variable's name), in that order, and stops
//! at the first failure. The tests run under cargo-nextest
//! (one process per test, in parallel) when it is installed, else under `cargo test`; doc
//! tests are skipped either way, as the workspace has none.
//! `cargo xtask quick` runs through the local-path check for the edit loop.
//! The two release builds still run in `check` before every commit.
//!
//! `cargo xtask boundaries` checks crate dependency boundaries (`boundaries.rs`),
//! `cargo xtask paths` scans tracked files for local workspace paths (`paths.rs`),
//! `cargo xtask shipped` runs the shipped-programs check alone (`shipped.rs`), and
//! `cargo xtask bench-diff <base> <new> [--fail-pct <N>]` compares two benchmark reports
//! (`bench_diff.rs`).
//!
//! `cargo xtask e2e`, `cargo xtask bench`, `cargo xtask smooth` and `cargo xtask rec-test`
//! run the end-to-end cases, the benchmark, the smoothness measurement and the recording
//! test (`e2e.rs`, `bench.rs`, `smooth.rs`, `rec_test.rs`). All four take over the screen:
//! run them only when nobody uses the PC.
//! `cargo xtask soak` (`soak.rs`) runs the soak test; `--active` takes over the screen too.
//! `cargo xtask regsnap <file>` and `regdiff <before> <after>` snapshot and compare the
//! registry values snip can touch (`regsnap.rs`).
//! `cargo xtask smooth --help` and `cargo xtask rec-test --help` describe what they run and
//! their pass marks.
//! `cargo xtask uselog [--since <date>] [--log <path>]` (`uselog.rs`) reads the installed
//! Facet's own logs (read only) and prints how real opens went.
//! `cargo xtask hidden` (`hidden.rs`) runs the desktop tests that only show windows on a
//! desktop nobody sees: safe while the user works at the PC.
//! `cargo xtask demo` (`demo.rs`) films the README's takes; it takes over the screen too
//! (`cargo xtask demo --help`).

mod bench;
mod demo;
mod e2e;
mod hidden;
mod rec_test;
mod smooth;
mod soak;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Instant;

use xtask::{bench_diff, boundaries, licences, paths, regsnap, shipped, uselog};

const USAGE: &str = "usage: cargo xtask check | quick | licences | boundaries | paths | shipped | check-payload [<folder>] | bench-diff <base> <new> [--fail-pct <N>] | regsnap <file> | regdiff <before> <after> | e2e [--debug] [--unfocused] [--only zones] [--dir <folder>] [--build-only] \n                     | bench [--runs N] [--idle-minutes M] [--tool snip|snipping-tool] \n                     [--unfocused] [--gap-seconds N|--pause-s N] [--prefix-lead-ms N] [--grant-foreground] [--scenario picker|pin] [--region full]
                     [--out <file>] [--dir <folder>] | uselog [--since <date>] [--log <path>] | hidden [nextest args] | smooth [--only <name,...>] [--no-recorder] \n                     [--unfocused] [--split] [--out <file>] [--dir <folder>] [--help] \n                     | rec-test [--seconds N] [--countdown-runs N] [--out <file>] [--dir <folder>] [--help] 
                     | soak --active|--passive --hours N [--interval-minutes M] 
                     [--with-recording] [--with-ui] [--with-editor] [--out <file>] [--help] 
                     | demo [--only <take,...>] [--wide] [--out <folder>] [--dir <folder>] [--help]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["quick"] => report(check(true).map(|()| {
            println!("xtask: quick checks passed. Run cargo xtask check before committing.");
        })),
        ["check"] => match check(false) {
            Ok(()) => {
                println!("xtask: all checks passed");
                ExitCode::SUCCESS
            }
            Err(message) => {
                eprintln!("xtask: {message}");
                ExitCode::FAILURE
            }
        },
        ["licences"] => report(workspace_root().and_then(|root| {
            let metadata = cargo_metadata_value(&cargo(), &root)?;
            check_licences(&metadata)
        })),
        ["boundaries"] => report(workspace_root().and_then(|root| {
            let metadata = cargo_metadata_value(&cargo(), &root)?;
            check_boundaries(&metadata)
        })),
        ["paths"] => report(workspace_root().and_then(|root| check_paths(&root))),
        ["shipped"] => report(workspace_root().and_then(|root| check_shipped(&cargo(), &root))),
        ["check-payload"] => report(
            workspace_root()
                .and_then(|root| scan_shipped(&root, &root.join("target/ci-installer/files"))),
        ),
        ["check-payload", dir] => {
            report(workspace_root().and_then(|root| scan_shipped(&root, Path::new(dir))))
        }
        ["bench-diff", rest @ ..] => report(bench_diff::run(&to_strings(rest))),
        ["e2e", rest @ ..] => report(workspace_root().and_then(|root| {
            e2e::e2e(
                &cargo(),
                &root,
                &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        })),
        ["bench", rest @ ..] => report(workspace_root().and_then(|root| {
            bench::bench(
                &cargo(),
                &root,
                &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        })),
        ["smooth", rest @ ..] => report(workspace_root().and_then(|root| {
            smooth::smooth(
                &cargo(),
                &root,
                &rest.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        })),
        ["rec-test", rest @ ..] => report(
            workspace_root()
                .and_then(|root| rec_test::rec_test(&cargo(), &root, &to_strings(rest))),
        ),
        ["soak", rest @ ..] => {
            report(workspace_root().and_then(|root| soak::soak(&cargo(), &root, &to_strings(rest))))
        }
        ["hidden", rest @ ..] => report(
            workspace_root().and_then(|root| hidden::hidden(&cargo(), &root, &to_strings(rest))),
        ),
        ["demo", rest @ ..] => {
            report(workspace_root().and_then(|root| demo::demo(&cargo(), &root, &to_strings(rest))))
        }
        ["regsnap", rest @ ..] => report(regsnap::regsnap(&to_strings(rest))),
        ["regdiff", rest @ ..] => report(regsnap::regdiff(&to_strings(rest))),
        ["uselog", rest @ ..] => report(uselog::run(&to_strings(rest))),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn to_strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

fn report(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("xtask: {message}");
            ExitCode::FAILURE
        }
    }
}

/// One step of `check`: a cargo command, the tests, or one of the static guards.
enum Step {
    Cargo(&'static [&'static str]),
    Tests,
    Licences,
    Boundaries,
    Paths,
    Hooks,
    Shipped,
}

const STEPS: &[(&str, Step)] = &[
    ("fmt", Step::Cargo(&["fmt", "--all", "--", "--check"])),
    (
        "clippy",
        Step::Cargo(&[
            "clippy",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ]),
    ),
    // The shipped programs' code as the installer builds it: lib and bins only, so no
    // dev-dependency turns the `test-hooks` feature on (the step above lints with it on).
    (
        "clippy-shipped",
        Step::Cargo(&[
            "clippy",
            "-p",
            "snip-core",
            "-p",
            "snip-ui",
            "-p",
            "snip-video",
            "-p",
            "snip-update",
            "--",
            "-D",
            "warnings",
        ]),
    ),
    ("test", Step::Tests),
    ("licences", Step::Licences),
    ("boundaries", Step::Boundaries),
    ("paths", Step::Paths),
    ("hooks", Step::Hooks),
    ("shipped", Step::Shipped),
];

/// The tests under cargo-nextest: only slow and failing tests are listed, then a summary.
/// Features resolve as under `cargo test --workspace` (dev-dependencies included).
const NEXTEST: &[&str] = &[
    "nextest",
    "run",
    "--workspace",
    "--status-level",
    "slow",
    "--final-status-level",
    "slow",
];

/// The tests under `cargo test` when nextest is missing: every target but the doc tests.
const CARGO_TEST: &[&str] = &["test", "--workspace", "--lib", "--bins", "--tests"];

fn check(quick: bool) -> Result<(), String> {
    let root = workspace_root()?;
    let cargo = cargo();
    let all = Instant::now();
    // Licences and boundaries both inspect the same `cargo metadata` output; fetch and parse
    // it once on first need rather than spawning cargo and building the JSON DOM twice.
    let mut metadata_cache: Option<serde_json::Value> = None;
    let steps = STEPS
        .iter()
        .filter(|(_, step)| !quick || !matches!(step, Step::Hooks | Step::Shipped));
    let total = steps.clone().count();
    for (number, (name, step)) in steps.enumerate() {
        let label = format!("step {}/{total} ({name})", number + 1);
        println!("xtask: {label}");
        let started = Instant::now();
        let result = match step {
            Step::Cargo(args) => run_cargo(&cargo, &root, args),
            Step::Tests => run_tests(&cargo, &root),
            Step::Licences => {
                cached_metadata(&mut metadata_cache, || cargo_metadata_value(&cargo, &root))
                    .and_then(check_licences)
            }
            Step::Boundaries => {
                cached_metadata(&mut metadata_cache, || cargo_metadata_value(&cargo, &root))
                    .and_then(check_boundaries)
            }
            Step::Paths => check_paths(&root),
            Step::Hooks => check_hooks(&cargo, &root),
            Step::Shipped => check_shipped(&cargo, &root),
        };
        result.map_err(|e| format!("{label} failed: {e}"))?;
        println!(
            "xtask: {label} took {:.1} s",
            started.elapsed().as_secs_f64()
        );
    }
    let command = if quick { "quick" } else { "check" };
    println!("xtask: {command} took {:.1} s", all.elapsed().as_secs_f64());
    Ok(())
}

/// The workspace's tests: under nextest when `cargo nextest` runs, else `cargo test`.
fn run_tests(cargo: &OsString, root: &Path) -> Result<(), String> {
    let has_nextest = Command::new(cargo)
        .args(["nextest", "--version"])
        .current_dir(root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if has_nextest {
        run_cargo(cargo, root, NEXTEST)
    } else {
        println!(
            "xtask: cargo-nextest not found (install it with `cargo install cargo-nextest`); \
             running `cargo {}` instead",
            CARGO_TEST.join(" ")
        );
        run_cargo(cargo, root, CARGO_TEST)
    }
}

/// The workspace root: the parent of this crate's directory.
fn workspace_root() -> Result<PathBuf, String> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot find the workspace root".to_string())
}

/// The cargo that started us, so the pinned toolchain is used throughout.
fn cargo() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

fn run_cargo(cargo: &OsString, root: &Path, args: &[&str]) -> Result<(), String> {
    let status = Command::new(cargo)
        .args(args)
        .current_dir(root)
        .status()
        .map_err(|e| format!("cannot run `cargo {}`: {e}", args.join(" ")))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`cargo {}` exited with {status}", args.join(" ")))
    }
}

/// The one platform snip is built for. The licence check covers the packages built for
/// it, not those other platforms or `cfg` flags would pull in (GPUI's tree holds
/// `libfuzzer-sys`, NCSA, only under `cfg(fuzzing)`).
const TARGET: &str = "x86_64-pc-windows-msvc";

fn cargo_metadata(cargo: &OsString, root: &Path) -> Result<String, String> {
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--filter-platform",
            TARGET,
        ])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run `cargo metadata`: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "`cargo metadata` exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|e| format!("`cargo metadata` output is not UTF-8: {e}"))
}

/// The parsed `cargo metadata` in `cache`, fetched by `fetch` on first use. A failed fetch
/// is returned (not kept), so it becomes the result of the step that needed it.
fn cached_metadata(
    cache: &mut Option<serde_json::Value>,
    fetch: impl FnOnce() -> Result<serde_json::Value, String>,
) -> Result<&serde_json::Value, String> {
    if cache.is_none() {
        *cache = Some(fetch()?);
    }
    cache
        .as_ref()
        .ok_or_else(|| "cargo metadata was not kept".to_owned())
}

fn cargo_metadata_value(cargo: &OsString, root: &Path) -> Result<serde_json::Value, String> {
    let json = cargo_metadata(cargo, root)?;
    serde_json::from_str(&json).map_err(|e| format!("cargo metadata output is not valid JSON: {e}"))
}

fn check_licences(metadata: &serde_json::Value) -> Result<(), String> {
    let failed = licences::failures_in_value(metadata, licences::ALLOWED)?;
    if failed.is_empty() {
        return Ok(());
    }
    for f in &failed {
        eprintln!(
            "  {} {}: {} ({})",
            f.name,
            f.version,
            f.licence.as_deref().unwrap_or("no licence"),
            f.reason
        );
    }
    Err(format!(
        "{} package(s) fail the licence check; ask the user before adding any licence",
        failed.len()
    ))
}

fn check_boundaries(metadata: &serde_json::Value) -> Result<(), String> {
    let violations = boundaries::check_value(metadata)?;
    if violations.is_empty() {
        return Ok(());
    }
    for v in &violations {
        eprintln!("  {} ({})", v.chain.join(" -> "), v.reason);
    }
    Err(format!(
        "{} dependency boundary violation(s) found",
        violations.len()
    ))
}

/// Builds the programs as the tools do (`test-hooks` on) and fails unless each holds the
/// hooks' marker ([`shipped::has_hooks_marker`]).
fn check_hooks(cargo: &OsString, root: &Path) -> Result<(), String> {
    let dir = e2e::build_shipped(cargo, root, true)?;
    e2e::verify_hooks(&dir, true)?;
    println!(
        "xtask: the tools' build of {} holds the test hooks",
        shipped::PROGRAMS.join(", ")
    );
    Ok(())
}

/// Builds the shipped programs as the installer does (no `test-hooks`) and fails when one
/// of them holds the hooks' marker, a developer or test variable's name
/// ([`shipped::snip_names`]) or a path of the PC they were built on
/// ([`shipped::drive_paths`]).
fn check_shipped(cargo: &OsString, root: &Path) -> Result<(), String> {
    let dir = e2e::build_shipped(cargo, root, false)?;
    scan_shipped(root, &dir)
}

/// How many paths of one program are printed; the rest is only counted.
const PATHS_SHOWN: usize = 10;

/// CI downloads the two independent builds. Apply the same guard to the
/// staged payload that a local release applies to its freshly built binaries.
fn scan_shipped(root: &Path, dir: &Path) -> Result<(), String> {
    e2e::verify_models(root, dir)?;
    let mut found = 0;
    let mut paths = 0;
    let programs = [shipped::PROGRAMS.as_slice(), &["facet-update.exe"]].concat();
    for &program in &programs {
        let path = dir.join(program);
        let bytes =
            std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        e2e::verify_hooks_bytes(&path, &bytes, false)?;
        if let Some(marker) = shipped::scrolling_leak(&bytes) {
            return Err(format!("{program} contains scrolling capture ({marker:?})"));
        }
        if shipped::PROGRAMS.contains(&program) {
            shipped::check_offline(program, &bytes)?;
        }
        let names = shipped::snip_names(&bytes);
        for name in &names {
            eprintln!("  {program}: {name}");
        }
        found += names.len();
        let local = shipped::drive_paths(&bytes);
        for path in local.iter().take(PATHS_SHOWN) {
            eprintln!("  {program}: {path}");
        }
        paths += local.len();
    }
    if paths > 0 {
        return Err(format!(
            "{paths} path(s) of the PC that built them in the shipped programs: remap the \
             folder (installer/build.ps1 and `shipped_rustflags`)"
        ));
    }
    if found == 0 {
        println!(
            "xtask: no networking imports in {}. No scrolling capture, developer or test variable and no local path in {}",
            shipped::PROGRAMS.join(", "),
            programs.join(", ")
        );
        return Ok(());
    }
    Err(format!(
        "{found} developer or test variable name(s) in the shipped programs: read them only \
         with the crate's `test-hooks` feature (`snip_win::test_var_os!`)"
    ))
}

fn check_paths(root: &Path) -> Result<(), String> {
    let leaks = paths::check_repo(root)?;
    if leaks.is_empty() {
        return Ok(());
    }
    for leak in &leaks {
        eprintln!("  {}:{}: {}", leak.path, leak.line, leak.text);
    }
    Err(format!(
        "{} local workspace path leak(s) in tracked files",
        leaks.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed `cargo metadata` must come back as the step's own result, so `check` names
    /// the step that failed; a fetched one is kept for the next step.
    #[test]
    fn metadata_is_fetched_once_and_a_failed_fetch_is_the_step_s_result() {
        let mut cache = None;
        let failed = cached_metadata(&mut cache, || Err("no cargo".to_owned()));
        assert_eq!(failed.err(), Some("no cargo".to_owned()));
        assert!(cache.is_none());
        let mut fetches = 0;
        for _ in 0..2 {
            let got = cached_metadata(&mut cache, || {
                fetches += 1;
                Ok(serde_json::json!({ "packages": [] }))
            });
            assert_eq!(got.ok(), Some(&serde_json::json!({ "packages": [] })));
        }
        assert_eq!(fetches, 1);
    }
}
