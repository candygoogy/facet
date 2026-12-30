//! Fail closed before settings, input, pattern windows or clipboard cleanup.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use snip_ipc::{Reply, Request, send_with, session_pipe_name};
use snip_win::test_copy::{KeptApartBy, test_command_with_others};

use super::{Args, Ctx, Proc, record};

/// Core can apply Windows settings before it even opens its pipe. Give a build that
/// ignores SNIP_DATA_DIR a private fallback too, and make Journal::open fail in both
/// locations. Without a journal Core refuses all Windows changes even if the second
/// hook is missing. An empty logs directory skips first-run UI without seeding settings.
/// Require new directories so a previous run's log cannot vouch for this process.
fn prepare(dir: &Path) -> Result<(), String> {
    for name in ["logs", "journal.toml"] {
        let path = dir.join(name);
        std::fs::create_dir(&path).map_err(|e| format!("create {}: {e}", path.display()))?;
    }
    Ok(())
}

/// The server PID comes from Windows, on the connection that answered Status.
fn server(pipe: &str) -> Option<u32> {
    let mut pid = None;
    let reply = send_with(pipe, &Request::Status, 150, |id| pid = Some(id));
    match reply {
        Ok(Reply::Status { .. }) => pid,
        _ => None,
    }
}

/// Never run an unverified "facet quit". Ask only a pipe whose server is the
/// child we still hold. Proc's drop kills and reaps it if it hangs on exit.
pub(super) fn request_quit(child: &mut Proc, pipe: &str) -> bool {
    if server(pipe) != Some(child.pid()) || !matches!(child.0.try_wait(), Ok(None)) {
        return false;
    }
    let _ = snip_ipc::send(pipe, &Request::Quit, 250);
    true
}

fn quit_child(child: &mut Proc, pipe: &str, grace: Duration) -> bool {
    if !request_quit(child, pipe) {
        return false;
    }
    snip_e2e::sys::wait_for(grace, || matches!(child.0.try_wait(), Ok(Some(_))));
    true
}

impl Ctx {
    fn fallback(&self) -> PathBuf {
        self.data.join("fallback")
    }

    /// A command for the Facet under test, with the variables that keep it off the user's
    /// settings; an error when it, or a program beside it, would ignore them.
    pub(super) fn snip_command(&self) -> Result<Command, String> {
        let mut c = test_command_with_others(&self.snip, KeptApartBy::DataFolder)?;
        c.env("SNIP_DATA_DIR", &self.data)
            .env("SNIP_NO_SYSTEM_CHANGES", "1")
            .env("APPDATA", self.fallback())
            .env("LOCALAPPDATA", self.fallback());
        Ok(c)
    }

    pub(super) fn start_snip(&self, args: &Args) -> Result<Proc, String> {
        let mut command = self.snip_command()?;
        if args.command == "smooth" {
            command.env("SNIP_FRAME_TRACE", args.dir.join("frame-trace.csv"));
        } else if args.command == "demo" {
            command.env(snip_win::DEMO_SHOW_CHROME_VAR, "1");
        }
        let fallback = self.fallback().join("Facet");
        std::fs::create_dir_all(&fallback)
            .map_err(|e| format!("create {}: {e}", fallback.display()))?;
        prepare(&fallback)?;
        prepare(&self.data)?;
        let pipe = session_pipe_name(Some(&self.data)).map_err(|e| format!("test pipe: {e:?}"))?;
        let default_pipe = session_pipe_name(None).map_err(|e| format!("default pipe: {e:?}"))?;
        let fallback_settings = fallback.join("settings.toml");
        let mut child = Proc(
            command
                .spawn()
                .map_err(|e| format!("start {}: {e}", self.snip.display()))?,
        );
        record::note_core(child.pid());
        let end = Instant::now() + Duration::from_secs(3);
        let grace = Duration::from_millis(500);
        while Instant::now() < end && matches!(child.0.try_wait(), Ok(None)) {
            // A build without hooks writes first_run_done in the fallback. End it
            // as soon as its pipe opens. A test pipe opens after the settings
            // watcher starts, but the log writer can still be catching up.
            if fallback_settings.exists() {
                if quit_child(&mut child, &default_pipe, grace) {
                    break;
                }
            } else if snip_e2e::isolation::confirmed(child.pid(), server(&pipe), &self.log.text()) {
                self.snip_pid.set(child.pid());
                return Ok(child);
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        if matches!(child.0.try_wait(), Ok(None)) {
            quit_child(&mut child, &pipe, grace);
        }
        Err(format!(
            "Facet test copy ignored SNIP_DATA_DIR: built without the test-hooks feature? \
             Could not confirm process {} on the test pipe with SNIP_NO_SYSTEM_CHANGES=1 in {}.",
            child.pid(),
            self.data.display()
        ))
    }

    pub(super) fn stop_snip(&self, mut snip: Proc) {
        self.snip_pid.set(0);
        if let Ok(pipe) = session_pipe_name(Some(&self.data)) {
            quit_child(&mut snip, &pipe, Duration::from_secs(5));
        }
        if matches!(snip.0.try_wait(), Ok(None)) {
            eprintln!("harness: Facet did not quit; ending it");
        }
    }
}
