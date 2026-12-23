//! `cargo xtask hidden [nextest arguments...]`: runs the desktop tests that only show
//! windows on a desktop nobody sees (`snip-e2e`'s `hidden.exe`), so they run while the user
//! works at the PC, while it is locked, or with the screen off. Their windows never appear,
//! never take the focus and never get the user's keys or pointer.
//!
//! Only the tests in [`HIDDEN_SAFE`] run: each was read to check that it neither captures a
//! monitor, sends input, moves the pointer nor uses the clipboard (the hidden desktop shares
//! the user's clipboard), and was seen passing there. Add a test only after the same check.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

/// The nextest filter of the `#[ignore]`d desktop tests that are safe and pass on a hidden
/// desktop (2026-12-23).
pub const HIDDEN_SAFE: &str = "\
    test(=renderer::window_targets_present) \
    | test(=window::toast_host::tests::a_newer_toast_takes_the_window_where_it_is_and_a_capture_clears_it_at_once) \
    | test(=preview_window::tests::times_out_with_exactly_one_dismissed) \
    | test(=preview_window::tests::a_newer_card_takes_the_window_where_it_is_and_a_capture_clears_it_at_once)";

/// The packages that hold the tests of [`HIDDEN_SAFE`].
const PACKAGES: &[&str] = &["snip-render", "snip-core"];

/// The arguments of the nextest run, before the caller's `extra`.
pub fn nextest_args(extra: &[String]) -> Vec<String> {
    let mut args: Vec<String> = ["nextest", "run", "--locked", "--no-fail-fast"]
        .map(str::to_owned)
        .to_vec();
    for p in PACKAGES {
        args.extend(["-p".to_owned(), (*p).to_owned()]);
    }
    args.extend(
        ["--run-ignored", "only", "-E", HIDDEN_SAFE]
            .map(str::to_owned)
            .to_vec(),
    );
    args.extend(extra.iter().cloned());
    args
}

pub fn hidden(cargo: &OsString, root: &Path, extra: &[String]) -> Result<(), String> {
    let status = Command::new(cargo)
        .args(["build", "--locked", "-p", "snip-e2e", "--bin", "hidden"])
        .current_dir(root)
        .status()
        .map_err(|e| format!("cannot build hidden.exe: {e}"))?;
    if !status.success() {
        return Err(format!("building hidden.exe exited with {status}"));
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let hidden = target.join("debug").join("hidden.exe");
    let status = Command::new(&hidden)
        .args(["--timeout-s", "3600", "--"])
        .arg(cargo)
        .args(nextest_args(extra))
        .current_dir(root)
        .status()
        .map_err(|e| format!("cannot run {}: {e}", hidden.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("the hidden run exited with {status}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_listed_ignored_tests_run_and_extra_arguments_come_last() {
        let args = nextest_args(&["--no-capture".to_owned()]);
        let at = |a: &str| args.iter().position(|x| x == a).unwrap();
        assert_eq!(args[at("--run-ignored") + 1], "only");
        assert_eq!(args[at("-E") + 1], HIDDEN_SAFE);
        assert_eq!(args.last().map(String::as_str), Some("--no-capture"));
        // Every filter term names one test exactly; no pattern can pull in another test.
        for term in HIDDEN_SAFE.split('|') {
            assert!(term.trim().starts_with("test(="), "{term}");
        }
    }
}
