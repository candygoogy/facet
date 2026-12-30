//! Core's parts, shared by `facet.exe` and its tests.

mod app;
pub mod cleanup;
mod command;
mod compositor_stats;
mod editor;
mod editor_window;
mod frame_pacing;
mod frame_trace;
mod idle_trim;
mod ime;
mod ipc_server;
mod late_latch;
pub mod logging;
mod markup;
mod notify;
mod open_picture;
mod overlay_window;
mod picker;
mod pin;
mod pointer_watch;
mod prefix_warm;
mod preview_window;
mod record_flow;
mod scan_state;
pub mod sharing;
pub mod shell_launch;
pub mod shell_setup;
mod sound;
mod text_actions;
mod tool_memory;
mod tray_menu;
mod turn_watch;
mod ui_helper;
mod uia;
mod vblank_guard;
mod video_helper;
mod vrr_pacer;
mod warm;
mod watch;
mod win_input;
mod window_copy;

pub use app::{
    App, AppHandle, Applied, CALL_WAIT, CopyDone, CopyFileFn, DATA_DIR_VAR, NO_SYSTEM_CHANGES_VAR,
    Options, RevealFn, TEST_REGISTRY_VAR, TrayFactory, TrayIcon, UiLauncher, no_full_screen,
    ran_before, system_store, test_registry,
};
pub use command::{
    Command, LINK_ECHO, Switch, USAGE, UiWindow, link_is_echo, mode_from_name, name_from_mode,
    parse_command, window_may_carry,
};
pub use editor::{MAX_ZOOM, MIN_ZOOM, ZOOM_STEP, Zoom, window_size};
pub use editor_window::{
    AUTO_COPY_HOLD, Editor, EditorOptions, EditorRequest, EditorSource, PinSource,
};
pub use ipc_server::{KeptIpc, answer, core_pipe_name, keep_ipc, request_for, start_ipc};
pub use notify::{ClipNotice, Notice, Notifier, NotifierFactory, no_notifier, windows_notifier};
pub use open_picture::cli_error_message;
pub use overlay_window::{CloseReason, Overlay, OverlayResult};
pub use pin::{ClosedPin, PIN_HINT_TIMES, PinEvent, PinId, PinManager, PinOptions, PinRequest};
pub use preview_window::Preview;
pub use record_flow::{RecordRefusal, RecordSelection, start_recording};
pub use snip_render::window::Toast;
pub use snip_render::{PreviewAction, PreviewNote};
pub use sound::warm_capture_sound;
pub use text_actions::{RedactOptions, TextActions, TextSink, TextState};
pub use tool_memory::ToolMemory;
pub use ui_helper::{helper_path, start_ui};
pub use video_helper::{
    VIDEO_HELPER, VideoChild, VideoLauncher, send_to_helper, start_video_helper, video_helper_path,
};

#[cfg(test)]
mod fixtures {
    use snip_geometry::Rect;
    use snip_render::SwapSample;

    /// Reserve a fresh directory without reusing files from an interrupted test.
    pub(super) fn test_dir(tag: &str) -> std::path::PathBuf {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join("target/tmp");
        std::fs::create_dir_all(&root).unwrap();
        let mut attempt = 0;
        loop {
            let dir = root.join(format!("snip-{tag}-{}-{attempt}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return dir,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => attempt += 1,
                Err(e) => panic!("cannot create test directory: {e}"),
            }
        }
    }

    pub(super) const fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    pub(super) fn sample(present: u32, refresh: u32, qpc: i64) -> Option<SwapSample> {
        Some(SwapSample {
            present_count: present,
            present_refresh_count: refresh,
            sync_refresh_count: refresh,
            sync_qpc: qpc,
        })
    }
}
