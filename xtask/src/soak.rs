//! `cargo xtask soak --active|--passive --hours N [...]`: builds optimised `facet.exe`,
//! `facet-video.exe`, `facet-ui.exe`, `pattern.exe` and the harness, then runs `harness soak`.
//! `--active` takes over the screen, the keyboard and the clipboard for
//! the whole run: only when nobody uses the PC. `--passive` touches nothing; it samples the
//! user's running Facet.

use crate::e2e::Harness;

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

pub(super) const COMMAND: Harness = Harness {
    command: "soak",
    suffix: "-soak",
    usage: USAGE,
    switches: &[
        "--debug",
        "--active",
        "--passive",
        "--with-recording",
        "--with-ui",
        "--with-editor",
    ],
    values: &["--hours", "--interval-minutes"],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::to_strings as args;
}
