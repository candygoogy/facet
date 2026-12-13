//! facet-video.exe: Facet's video helper. See the library's documentation.

#![windows_subsystem = "windows"]

use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;

use snip_video::{USAGE, link, parse_command, run};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};

/// Daily log files kept.
const KEEP_FILES: usize = 7;

fn main() -> ExitCode {
    snip_win::mark_test_hooks!();
    let started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let launch = match parse_command(&args) {
        Ok((folders, l)) => {
            link::set_folders(folders);
            l
        }
        Err(e) => {
            snip_win::print_to_console(&format!("facet-video: {e}\n{USAGE}\n"));
            return ExitCode::from(2);
        }
    };
    // Only in the data folder Core named (or a test copy's): never one guessed.
    let _log = link::data_dir().and_then(|d| init_log(&d.join("logs")));
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        default_hook(info);
    }));
    // Windows' contrast theme, read once here and again only on its change messages.
    snip_render::contrast::refresh();
    ExitCode::from(run(launch, &args, started))
}

/// The helper's log: `<data>\logs\video-helper.<date>.log`, a file a day, 7 kept. Its own
/// name, so Core's clean-up of its `facet.*` files never counts it.
fn init_log(dir: &Path) -> Option<WorkerGuard> {
    std::fs::create_dir_all(dir).ok()?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("video-helper")
        .filename_suffix("log")
        .max_log_files(KEEP_FILES)
        .build(dir)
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
