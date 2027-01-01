//! `cargo xtask rec-test [--seconds 120] [--out <file>] [--dir <folder>]`: builds optimised
//! `facet.exe`, `facet-video.exe`, `pattern.exe` and the harness, then runs `harness
//! rec-test` which records the animated test pattern and reads each clip
//! back against the recording targets. The harness does the measuring; this crate gains no media code.
//!
//! It takes over the screen, the keyboard, the mouse and the speakers (the pattern's tone)
//! for about `4 × seconds + 40` seconds: run it only when nobody uses the PC. Its numbers
//! count only when the user starts it from their own terminal (the result's header says
//! `provisional` otherwise).

use crate::e2e::Harness;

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
                  (default target\\snip-e2e-rec)";

pub(super) const COMMAND: Harness = Harness {
    command: "rec-test",
    suffix: "-rec",
    usage: USAGE,
    switches: &[],
    values: &["--seconds", "--countdown-runs"],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e2e::Options;
    use crate::to_strings as args;

    #[test]
    fn seconds_and_out_go_to_the_harness_and_the_folder_stays_here() {
        assert_eq!(COMMAND.parse(&[]), Ok(Options::default()));
        assert_eq!(
            COMMAND.parse(&args(&[
                "--seconds",
                "10",
                "--dir",
                "D:\\x",
                "--out",
                "r.txt"
            ])),
            Ok(Options {
                help: false,
                debug: false,
                split: false,
                harness: args(&["--seconds", "10", "--out", "r.txt"]),
                dir: Some("D:\\x".to_owned()),
            })
        );
        assert!(COMMAND.parse(&args(&["--seconds"])).is_err());
        assert!(COMMAND.parse(&args(&["--seconds", "0"])).is_err());
        assert!(COMMAND.parse(&args(&["--seconds", "ten"])).is_err());
        assert!(COMMAND.parse(&args(&["--runs", "3"])).is_err());
        assert_eq!(
            COMMAND
                .parse(&args(&["--countdown-runs", "5"]))
                .map(|o| o.harness),
            Ok(args(&["--countdown-runs", "5"]))
        );
        assert!(COMMAND.parse(&args(&["--countdown-runs", "0"])).is_err());
        // `--help` builds nothing.
        assert!(COMMAND.parse(&args(&["--help"])).is_ok_and(|o| o.help));
        assert!(COMMAND.parse(&args(&["-h"])).is_ok_and(|o| o.help));
    }
}
