//! Headless UI fixtures shared by the Home, Settings and main-window tests.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::{Modifiers, VisualTestContext};
use snip_ipc::{Always, IpcError, RecordingAudio, Reply, Request, Server};
use snip_settings::Settings;
use snip_ui::client::{CoreClient, CoreLink, Tell};

/// Include the process, time and counter so parallel tests use distinct pipes.
pub(super) fn random_name(prefix: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        r"\\.\pipe\{prefix}-{}-{nanos}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The test client checks whether the fake replies without ever starting facet.exe.
struct TestLink(CoreClient);

impl CoreLink for TestLink {
    fn send(&self, request: Request) -> Result<Reply, IpcError> {
        self.0.send(request)
    }

    fn start_if_needed(&self) -> bool {
        self.0.status().is_some()
    }
}

pub(super) fn link(pipe: String) -> Arc<dyn CoreLink> {
    Arc::new(TestLink(CoreClient::on_pipe(pipe)))
}

/// What Core says of itself.
pub(super) fn status(paused: bool, first_run_done: bool) -> Reply {
    Reply::Status {
        audio: None,
        paused,
        recording: false,
        hook_alive: true,
        version: "test".into(),
        always: Always::Off,
        failed_shortcuts: vec![],
        first_run_done,
    }
}

/// A fake Core on a pipe of the test's own: answers `Status` (not paused and set up at
/// first; Pause and Resume change that) and everything else with `Ok`, and keeps every
/// request but the two for its status. It owns the audio switches, as Core does.
pub(super) struct FakeCore {
    _server: Server,
    seen: Arc<Mutex<Vec<Request>>>,
    pub(super) paused: Arc<AtomicBool>,
    pub(super) setup_done: Arc<AtomicBool>,
    pub(super) audio: Arc<Mutex<RecordingAudio>>,
    pub(super) pipe: String,
}

impl FakeCore {
    pub(super) fn start() -> FakeCore {
        FakeCore::with(Always::Off, vec![], true)
    }

    pub(super) fn with(always: Always, failed: Vec<String>, first_run_done: bool) -> FakeCore {
        let pipe = random_name("snip-ui-test");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let paused = Arc::new(AtomicBool::new(false));
        let setup_done = Arc::new(AtomicBool::new(first_run_done));
        let (log, says) = (Arc::clone(&seen), Arc::clone(&paused));
        let done = Arc::clone(&setup_done);
        let audio = Arc::new(Mutex::new(RecordingAudio {
            microphone: false,
            system_sound: true,
        }));
        let in_use = Arc::clone(&audio);
        let server = Server::listen(&pipe, move |request| {
            if let Request::SettingsStatus(clicks) = &request {
                let mut audio = in_use.lock().unwrap();
                if let Some(click) = clicks.microphone {
                    audio.microphone = click.value;
                }
                if let Some(click) = clicks.system_sound {
                    audio.system_sound = click.value;
                }
            }
            match request {
                Request::Status | Request::SettingsStatus(_) => {
                    let mut reply =
                        status(says.load(Ordering::Relaxed), done.load(Ordering::Relaxed));
                    if let Reply::Status {
                        audio,
                        always: state,
                        failed_shortcuts,
                        ..
                    } = &mut reply
                    {
                        *audio = Some(*in_use.lock().unwrap());
                        state.clone_from(&always);
                        failed_shortcuts.clone_from(&failed);
                    }
                    return reply;
                }
                Request::Pause => says.store(true, Ordering::Relaxed),
                Request::Resume => says.store(false, Ordering::Relaxed),
                _ => {}
            }
            log.lock().unwrap().push(request);
            Reply::Ok
        })
        .unwrap();
        FakeCore {
            _server: server,
            seen,
            paused,
            setup_done,
            audio,
            pipe,
        }
    }

    pub(super) fn seen(&self) -> Vec<Request> {
        self.seen.lock().unwrap().clone()
    }

    pub(super) fn link(&self) -> Arc<dyn CoreLink> {
        link(self.pipe.clone())
    }
}

pub(super) struct Quiet;

impl Tell for Quiet {
    fn tell(&self, _: Request) {}
}

/// A test's own folder, gone with the test.
pub(super) struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A fresh folder of this test's own beside the test program, under cargo's target folder
/// (never C:'s temp, never the real settings folder), with `settings.toml` holding `text`
/// (no file for `None`).
pub(super) fn scratch(suite: &str, tag: &str, text: Option<&str>) -> (Scratch, PathBuf) {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().join(format!("snip-ui-{suite}-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    if let Some(text) = text {
        std::fs::write(&path, text).unwrap();
    }
    (Scratch(dir), path)
}

pub(super) fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

pub(super) fn read(path: &Path) -> Settings {
    snip_settings::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// `debug_bounds` takes a `'static` name.
pub(super) fn leak(name: String) -> &'static str {
    Box::leak(name.into_boxed_str())
}

pub(super) fn click(cx: &mut VisualTestContext, selector: impl Into<String>) {
    let selector = leak(selector.into());
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("no {selector} in the window"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    draw(cx);
}
