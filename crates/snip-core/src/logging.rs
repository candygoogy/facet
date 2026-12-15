//! The log: `tracing` events written to `<data_dir>\logs\facet.<date>.log`, a new file each
//! day, the last 7 kept.
//!
//! Never log window titles or what is on the clipboard.

use std::io::Write;
use std::path::Path;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use windows::Win32::System::SystemInformation::GetLocalTime;

/// How many daily files are kept.
const KEEP_FILES: usize = 7;

/// Starts logging to `logs_dir` for the whole process. Keep the guard until the program
/// ends: dropping it writes out what is still buffered.
///
/// Returns `None` when the folder or the file cannot be made, or when logging was already
/// started; the program then runs without a log.
pub fn init(logs_dir: &Path) -> Option<WorkerGuard> {
    std::fs::create_dir_all(logs_dir).ok()?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("facet")
        .filename_suffix("log")
        .max_log_files(KEEP_FILES)
        .build(logs_dir)
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_target(false)
        .with_max_level(tracing::Level::INFO)
        .try_init()
        .ok()?;
    Some(guard)
}

/// The file panics are written to, in the logs folder. Its name does not start with
/// `facet`, so the daily clean-up leaves it alone.
const PANIC_FILE: &str = "panic.log";

/// Makes every panic leave a record in `logs_dir\panic.log`, then runs the default hook.
///
/// Core has no console, so without this a panic ends it without a trace. The record is
/// written at once, not through the log's background writer: a panic inside a window
/// procedure aborts the process before that writer catches up.
pub fn log_panics(logs_dir: &Path) {
    let file = logs_dir.join(PANIC_FILE);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        append_panic(&file, &format!("{info}\n{backtrace}"));
        default(info);
    }));
}

/// Appends one panic record, with the local time, to `file`. Errors are ignored: nothing
/// is left to report them to.
fn append_panic(file: &Path, text: &str) {
    // SAFETY: plain call.
    let t = unsafe { GetLocalTime() };
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    else {
        return;
    };
    let _ = writeln!(
        f,
        "--- {:04}-{:02}-{:02} {:02}:{:02}:{:02} panic\n{text}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
}

/// Crash records, in `panic.log` beside the panic records (shared with facet-ui).
pub use snip_win::CrashLog;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_records_are_appended() {
        // Under the workspace target folder on D:, never the C: temp folder.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp")
            .join(format!("snip-core-panic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok();
        let file = dir.join(PANIC_FILE);
        append_panic(&file, "first");
        append_panic(&file, "second");
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(text.matches(" panic\n").count(), 2);
        assert!(matches!((text.find("first"), text.find("second")), (Some(a), Some(b)) if a < b));
        assert!(text.starts_with("--- "));
    }
}
