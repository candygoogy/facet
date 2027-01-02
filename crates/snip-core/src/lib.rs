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
    App, AppHandle, DATA_DIR_VAR, Options, TrayIcon, ran_before, system_store, test_registry,
};
pub use command::{
    Command, Switch, USAGE, UiWindow, name_from_mode, parse_command, window_may_carry,
};
pub use editor::{MAX_ZOOM, Zoom, window_size};
pub use editor_window::{AUTO_COPY_HOLD, Editor, EditorOptions, EditorRequest, PinSource};
pub use ipc_server::{answer, core_pipe_name, keep_ipc, request_for};
pub use notify::{ClipNotice, Notice, Notifier};
pub use open_picture::cli_error_message;
pub use overlay_window::{Overlay, OverlayResult};
pub use pin::{ClosedPin, PinEvent, PinManager, PinOptions, PinRequest};
pub use preview_window::Preview;
pub use record_flow::{RecordRefusal, RecordSelection, start_recording};
pub use snip_render::{PreviewAction, PreviewNote};
pub use sound::warm_capture_sound;
pub use text_actions::TextActions;
pub use tool_memory::ToolMemory;
pub use ui_helper::start_ui;
pub use video_helper::{VideoChild, video_helper_path};

const WM_LOOK_WAKE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x52;

// A sent broadcast runs inside GetMessage. Post once to let the loop drain the change.
fn wake_for_look(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::WindowsAndMessaging::PostMessageW,
    };
    // SAFETY: a pointer-free wake to our own window.
    let _ = unsafe { PostMessageW(Some(hwnd), WM_LOOK_WAKE, WPARAM(0), LPARAM(0)) };
}

/// Whether `msg` may announce a Windows theme, accent, animation or contrast-theme change.
pub(crate) fn is_look_msg(msg: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_DWMCOLORIZATIONCOLORCHANGED, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
    };
    matches!(
        msg,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED | WM_THEMECHANGED
    )
}

/// Whether `msg` with `lparam` announces a Windows theme, accent or contrast-theme change.
/// Returns `(changed, contrast_changed)`.
pub(crate) fn look_changed(msg: u32, lparam: isize, contrast_seen: &mut u32) -> (bool, bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_DWMCOLORIZATIONCOLORCHANGED, WM_THEMECHANGED,
    };
    let contrast = snip_render::contrast::heard(msg, contrast_seen);
    let changed = contrast
        || matches!(msg, WM_DWMCOLORIZATIONCOLORCHANGED | WM_THEMECHANGED)
        || snip_win::is_theme_change(msg, lparam);
    (changed, contrast)
}

#[cfg(test)]
mod fixtures {
    use snip_geometry::Rect;
    use snip_render::SwapSample;

    pub(crate) fn take_look_wake(hwnd: windows::Win32::Foundation::HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};
        let msg = super::WM_LOOK_WAKE;
        // SAFETY: only the test window's private wake message on this thread.
        unsafe { PeekMessageW(&mut MSG::default(), Some(hwnd), msg, msg, PM_REMOVE) }.as_bool()
    }

    static CONTRAST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(crate) struct ContrastGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for ContrastGuard {
        fn drop(&mut self) {
            snip_render::contrast::set(None);
        }
    }

    pub(crate) fn contrast_guard() -> ContrastGuard {
        let guard = CONTRAST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        snip_render::contrast::set(None);
        ContrastGuard { _lock: guard }
    }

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
