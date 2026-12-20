//! Headless UI fixtures shared by the Home, Settings and main-window tests.

// Test helpers outside `#[test]` functions unwrap too.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use gpui::VisualTestContext;
use snip_ipc::{IpcError, Reply, Request};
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

pub(super) struct Quiet;

impl Tell for Quiet {
    fn tell(&self, _: Request) {}
}

/// A fresh folder of this test's own beside the test program, under cargo's target folder
/// (never C:'s temp, never the real settings folder), with `settings.toml` holding `text`
/// (no file for `None`).
pub(super) fn scratch(suite: &str, tag: &str, text: Option<&str>) -> (PathBuf, PathBuf) {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().join(format!("snip-ui-{suite}-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.toml");
    if let Some(text) = text {
        std::fs::write(&path, text).unwrap();
    }
    (dir, path)
}

pub(super) fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}
