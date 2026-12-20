//! Run logs and crash records. Never include captured content or file paths.
use snip_win::run_log::{self, Role};
use std::path::Path;

/// Start Core's writer, keeping the returned guard until normal shutdown.
pub fn init(logs_dir: &Path) -> Option<impl Drop> {
    run_log::init(logs_dir, Role::Core)
}

/// Keep caught panics distinct from fatal records written by the restart handler.
pub fn log_panics(logs_dir: &Path) {
    let log = CrashLog::open(logs_dir);
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log.caught_panic();
        default(info);
    }));
}

/// Synchronous, preopened crash records shared with the UI and video processes.
pub use snip_win::CrashLog;

#[cfg(test)]
pub(crate) use snip_win::run_log::events;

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
        let file = dir.join("panic.log");
        let _ = std::fs::write(&file, vec![0; 3 * 1024 * 1024]);
        let log = CrashLog::open(&dir);
        assert!(dir.join("panic.previous.log").metadata().unwrap().len() <= 2 * 1024 * 1024);
        log.crashed("first");
        log.crashed("second");
        let writer = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
        writer.set_len(1024 * 1024).unwrap();
        drop(writer);
        let helper = CrashLog::open(&dir);
        helper.outcome("helper");
        log.outcome("still here");
        let writer = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
        writer.set_len(2 * 1024 * 1024 - 64).unwrap();
        drop(writer);
        log.crashed(&"x".repeat(512));
        drop(helper);
        drop(log);
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(text.matches(" crash\n").count(), 2);
        assert!(matches!((text.find("first"), text.find("second")), (Some(a), Some(b)) if a < b));
        assert!(text.starts_with("--- "));
        assert!(text.contains("helper\nstill here\n"));
        assert!(text.ends_with("[crash record truncated]\n"));
    }
}
