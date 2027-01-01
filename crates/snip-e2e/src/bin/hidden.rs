//! `hidden [--timeout-s N] -- <program> [args...]`: runs a program, and everything it starts,
//! on a desktop nobody sees ([`snip_e2e::hidden`]), so tests that only show windows run while
//! the user works at the PC. Exits with the program's code, 124 when the time limit ended
//! it, or 3 when the user's clipboard changed during the run (a test used the clipboard,
//! which it must not do here, or the user copied something: run again before suspecting the
//! test).
//!
//! `hidden --report` prints where it runs: the self-test in `tests/all/hidden.rs` uses it.
//!
//! Never run tests that capture the screen, send input, move the pointer or use the clipboard
//! this way: see the module's notes. `cargo xtask hidden` runs the ones known to be safe.

use std::ffi::OsString;
use std::process::ExitCode;
use std::time::Duration;

use snip_e2e::hidden::{self, HIDDEN_DESKTOP_VAR, Place};

const USAGE: &str = "usage: hidden [--timeout-s N] -- <program> [args...] | hidden --report";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "--report") {
        return report();
    }
    let mut limit = None;
    let mut it = args.iter();
    let mut command = Vec::new();
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--timeout-s") => {
                let Some(s) = it.next().and_then(|s| s.to_str()?.parse::<u64>().ok()) else {
                    eprintln!("{USAGE}");
                    return ExitCode::from(2);
                };
                limit = Some(Duration::from_secs(s));
            }
            Some("--") => {
                command.extend(it.by_ref().cloned());
                break;
            }
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let Some((program, rest)) = command.split_first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let place = match Place::new("snip-hidden") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("hidden: cannot make the desktop: {e}");
            return ExitCode::from(2);
        }
    };
    eprintln!("hidden: running on {}", place.name());
    let before = snip_e2e::sys::clipboard_sequence();
    let rest: Vec<&std::ffi::OsStr> = rest.iter().map(OsString::as_os_str).collect();
    let code = match place.run(program, &rest, limit) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("hidden: {e}");
            return ExitCode::from(2);
        }
    };
    if snip_e2e::sys::clipboard_sequence() != before {
        eprintln!(
            "hidden: the user's clipboard changed during the run (a test used it, or the user \
             copied something)"
        );
        return ExitCode::from(3);
    }
    if code == 124 {
        eprintln!("hidden: time limit reached; everything the program started was ended");
    }
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

/// Prints `desktop=`, `input=` and `hidden_var=` lines.
fn report() -> ExitCode {
    let own = hidden::own_desktop().unwrap_or_default();
    println!("desktop={own}");
    println!("input={}", hidden::input_desktop().unwrap_or_default());
    println!(
        "hidden_var={}",
        std::env::var(HIDDEN_DESKTOP_VAR).unwrap_or_default()
    );
    ExitCode::SUCCESS
}
