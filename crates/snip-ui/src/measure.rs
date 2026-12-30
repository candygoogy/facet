//! The open measurement, `SNIP_UI_MEASURE=<ms>` (see the crate's documentation): the times
//! of an open's phases, kept while the variable is set and printed with its first frame.
//!
//! Each line is `<name>=<value>`: first `open=cold` (this process was started for the
//! window) or `open=warm` (the process ran already, lingering or warmed up ahead), then one
//! `<phase>_unix_us=<n>` per phase reached, in microseconds since 1970 (the clock
//! `GetSystemTimePreciseAsFileTime` reads), then `first_frame_unix_us` and
//! `presented_unix_us` as before, and, for a window made hidden, `shown_unix_us` (its first
//! show done, its first frame presented within it).
//!
//! Cold phases: `process_start` (Windows' creation time of the process), `main`,
//! `app_start` (before GPUI's application), `platform_ready` (application created),
//! `app_ready` (GPUI's start done, its GPU device made), `theme_read` and
//! `settings_read` (on the reading thread), `theme_applied`, `window_made`.
//! A warm open records `asked` on receipt and `gpu_attached` if it had to wake
//! the device. Compare `settings_read` with `window_made` to see the overlap.
//! `settings_needed` and `settings_joined` bracket the wait for that read.

use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The variable that turns the measurement on; read only with the `test-hooks` feature.
#[cfg(feature = "test-hooks")]
pub(crate) const MEASURE_VAR: &str = "SNIP_UI_MEASURE";

/// How an open began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opening {
    /// The process was started for this window.
    Cold,
    /// The process ran already.
    Warm,
}

/// The phases of the open being measured.
struct Record {
    opening: Opening,
    stamps: Vec<(&'static str, u128)>,
}

static RECORD: Mutex<Record> = Mutex::new(Record {
    opening: Opening::Cold,
    stamps: Vec::new(),
});

/// `SNIP_UI_MEASURE=<ms>`: how long after its first frame a measured window closes; `None`
/// when the measurement is off. Read once.
pub(crate) fn close_after() -> Option<Duration> {
    static AFTER: OnceLock<Option<Duration>> = OnceLock::new();
    *AFTER.get_or_init(|| {
        let ms: u64 = snip_win::test_var_os!(MEASURE_VAR)?
            .into_string()
            .ok()?
            .trim()
            .parse()
            .ok()?;
        Some(Duration::from_millis(ms))
    })
}

/// Starts the cold open's record: the process's creation and `main`. Call at the top of
/// `main`.
pub fn begin_process() {
    if close_after().is_none() {
        return;
    }
    let mut record = RECORD.lock().unwrap_or_else(PoisonError::into_inner);
    record.opening = Opening::Cold;
    if let Some(at) = snip_win::process_created_unix_us() {
        record.stamps.push(("process_start", at));
    }
    record.stamps.push(("main", unix_us()));
}

/// Starts a warm open's record: a later launch asked for a window.
pub(crate) fn begin_warm() {
    if close_after().is_none() {
        return;
    }
    let mut record = RECORD.lock().unwrap_or_else(PoisonError::into_inner);
    record.opening = Opening::Warm;
    record.stamps.clear();
    record.stamps.push(("asked", unix_us()));
}

/// Notes that `phase` was reached now, while the measurement is on.
pub(crate) fn stamp(phase: &'static str) {
    if close_after().is_none() {
        return;
    }
    let at = unix_us();
    RECORD
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .stamps
        .push((phase, at));
}

/// The record's lines, emptied for the next open.
pub(crate) fn take_lines() -> Vec<String> {
    let mut record = RECORD.lock().unwrap_or_else(PoisonError::into_inner);
    let stamps = std::mem::take(&mut record.stamps);
    lines(record.opening, &stamps)
}

/// `open=cold` or `open=warm`, then `<phase>_unix_us=<n>` per stamp.
fn lines(opening: Opening, stamps: &[(&'static str, u128)]) -> Vec<String> {
    let open = match opening {
        Opening::Cold => "cold",
        Opening::Warm => "warm",
    };
    std::iter::once(format!("open={open}"))
        .chain(
            stamps
                .iter()
                .map(|(phase, at)| format!("{phase}_unix_us={at}")),
        )
        .collect()
}

/// Microseconds since 1970 now.
pub(crate) fn unix_us() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the measuring tools read: `name=value` lines, the value a number for each phase.
    fn value<'a>(lines: &'a [String], name: &str) -> Option<&'a str> {
        lines
            .iter()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
    }

    #[test]
    fn the_lines_say_how_the_open_began_and_each_phase_s_time() {
        let cold = lines(
            Opening::Cold,
            &[("process_start", 10), ("main", 12), ("window_made", 90)],
        );
        assert_eq!(value(&cold, "open"), Some("cold"));
        assert_eq!(value(&cold, "process_start_unix_us"), Some("10"));
        assert_eq!(value(&cold, "main_unix_us"), Some("12"));
        assert_eq!(value(&cold, "window_made_unix_us"), Some("90"));
        let warm = lines(
            Opening::Warm,
            &[
                ("asked", 5),
                ("gpu_attached", 7),
                ("window_made", 18),
                ("settings_needed", 19),
                ("settings_read", 21),
                ("settings_joined", 22),
            ],
        );
        assert_eq!(value(&warm, "open"), Some("warm"));
        assert_eq!(value(&warm, "gpu_attached_unix_us"), Some("7"));
        assert_eq!(value(&warm, "settings_needed_unix_us"), Some("19"));
        assert_eq!(value(&warm, "settings_read_unix_us"), Some("21"));
        assert_eq!(value(&warm, "settings_joined_unix_us"), Some("22"));
        assert!(
            warm.iter().skip(1).all(|l| l
                .split_once("_unix_us=")
                .is_some_and(|(_, n)| n.parse::<u128>().is_ok())),
            "{warm:?}"
        );
    }
}
