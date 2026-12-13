//! facet-ui.exe: snip's windows helper. See the library's documentation for the command line.

#![windows_subsystem = "windows"]
#![forbid(unsafe_code)]

use std::process::ExitCode;

use snip_ui::client::instance_name;
use snip_ui::{USAGE, parse_ask};
use snip_win::{Launch, print_to_console, single_instance};

fn main() -> ExitCode {
    snip_win::mark_test_hooks!();
    snip_ui::measure::begin_process();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ask = match parse_ask(&args) {
        Ok(ask) => ask,
        Err(e) => {
            print_to_console(&format!("facet-ui: {e}\n{USAGE}\n"));
            return ExitCode::from(2);
        }
    };
    let guard = match single_instance(&instance_name(), &args) {
        // The copy that runs shows the window.
        Ok(Launch::Forwarded) => return ExitCode::SUCCESS,
        Ok(Launch::First(guard)) => guard,
        Err(e) => {
            print_to_console(&format!("facet-ui could not start: {e}\n"));
            return ExitCode::FAILURE;
        }
    };
    // `cool` with no copy running: nothing holds a GPU, nothing to start.
    if ask == snip_ui::Ask::Cool {
        return ExitCode::SUCCESS;
    }
    // Only the copy that runs reads (a forwarding one would read for nothing), and before
    // GPUI starts, so the reads overlap its start.
    let ahead = snip_ui::read_ahead(ask);
    snip_ui::run(ask, ahead, &guard);
    drop(guard);
    ExitCode::SUCCESS
}
