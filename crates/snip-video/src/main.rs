//! facet-video.exe: Facet's video helper. See the library's documentation.

#![windows_subsystem = "windows"]

use std::process::ExitCode;
use std::time::Instant;

use snip_video::{USAGE, link, parse_command, run};
use snip_win::run_log::{self, Role};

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
    let _log = link::data_dir().and_then(|d| run_log::init(&d.join("logs"), Role::Helper));
    if let Some(data) = link::data_dir() {
        let log = snip_win::CrashLog::open(&data.join("logs"));
        snip_win::install_crash_records(move |reason| {
            log.crashed(reason);
            log.outcome("video helper");
        });
    }
    // Windows' contrast theme, read once here and again only on its change messages.
    snip_render::contrast::refresh();
    ExitCode::from(run(launch, &args, started))
}
