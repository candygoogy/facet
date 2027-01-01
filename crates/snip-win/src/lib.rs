//! Windows basics: single instance, system queries, the settings-change journal, keys and
//! the restart after a crash.
//!
//! Thin safe wrappers over Windows calls. Every unsafe block states why it is sound.

/// The value of the developer or test environment variable `$name`, as
/// [`std::env::var_os`] gives it, in builds of the calling crate with its `test-hooks`
/// feature; `None`, as if it were unset, without it, where the name is not even compiled into
/// the program. The `cfg` is checked where the macro is used, so each crate that reads such a
/// variable has a `test-hooks` feature of its own (the shipped programs leave all of them off;
/// `cargo xtask check` scans them).
#[doc(hidden)]
#[macro_export]
macro_rules! test_var_os {
    ($name:expr) => {{
        #[cfg(feature = "test-hooks")]
        let value = ::std::env::var_os($name);
        #[cfg(not(feature = "test-hooks"))]
        let value: ::std::option::Option<::std::ffi::OsString> = ::std::option::Option::None;
        value
    }};
}

/// The bytes a program built with the test hooks holds, and one built without them never
/// does: [`mark_test_hooks!`] keeps them in each program's `main` under the calling crate's
/// `test-hooks` feature, and `cargo xtask` looks for them (present in the tools' builds,
/// absent from the shipped ones). Long and unlike any other text, so the optimiser cannot
/// fold it into instructions as it may a short literal.
pub const TEST_HOOKS_MARKER: &str = "facet/test-hooks-compiled-in/3c9e1d57b2a64f08";

/// The same for `SNIP_TEST_REGISTRY`, which only debug builds with the hooks read: held by
/// the function that reads it, so a program has these bytes exactly when it has that code.
/// The tests that rely on the variable look for them before they start a program
/// (`test_copy`).
pub const TEST_REGISTRY_MARKER: &str = "facet/test-registry-compiled-in/a81f60c2d94e7b35";

/// In a program's `main`: with the calling crate's `test-hooks` feature, keeps
/// [`TEST_HOOKS_MARKER`] in the program (its address handed to [`std::hint::black_box`],
/// which may read it); without it, nothing.
#[macro_export]
macro_rules! mark_test_hooks {
    () => {
        #[cfg(feature = "test-hooks")]
        let _ = ::std::hint::black_box($crate::TEST_HOOKS_MARKER.as_ptr());
    };
}

pub mod announce;
mod banner_click;
mod capture_exclusion;
mod clipboard_watch;
mod cloak;
mod com;
mod copier;
mod cover_window;
mod cursor;
mod d3d;
mod dialog;
mod error;
mod file_move;
mod footprint;
mod frame;
pub mod front;
mod graphics_ahead;
pub mod hang;
mod hidden_window;
mod instance;
mod journal;
mod keys;
pub mod legacy;
pub mod message_data;
mod mica;
mod mouse_trail;
pub mod notification;
pub mod on_top;
pub mod open_with;
#[cfg(feature = "test-hooks")]
pub mod overlay_probe;
mod pixels;
mod process;
mod recycle;
mod restart;
pub mod run_log;
mod save_failure;
pub mod screenclip;
mod session;
pub mod share;
mod shell_surface;
mod sound;
mod system;
pub mod taskbar;
#[cfg(feature = "test-hooks")]
pub mod test_copy;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod transfer_file;
mod tray;
pub mod wallpaper;
mod wheel_sink;
pub mod windows_records;

pub use banner_click::{BannerClick, BannerWindow, FeedMessages, find_banner, unpack_point};
pub use capture_exclusion::{
    DEMO_SHOW_CHROME_VAR, demo_show_chrome, leave_out_of_captures, leave_out_of_captures_unless,
};
pub use clipboard_watch::{
    CopyKind, active_window_area, clipboard_has_foreign_bitmap, clipboard_has_picture,
    clipboard_number, elevated_copy, listen_to_clipboard,
};
pub use cloak::{cloak_window, is_cloaked, wait_for_composition};
pub use com::Com;
#[cfg(feature = "test-support")]
pub use copier::with_overlapping_copies;
pub use copier::{
    CopyJob, Taken, Wake, background_off_thread, copy_off_thread, split, split_background,
    split_bands, start_copy_threads, wait_if_copy_active,
};
pub use cover_window::{COVER_STYLE, hidden_caption};
pub use cursor::{
    CursorFormat, CursorImage, CursorState, cursor_state, pointer_extent, pointer_hotspot,
};
pub use d3d::{create_d3d_with, protect_d3d};
pub use dialog::{
    CANCEL_LABEL, CloseChoice, DISCARD_LABEL, LossAction, SAVE_LABEL, UNSAVED_TEXT, UNSAVED_TITLE,
    ask_unsaved, confirm_loss, open_picture_dialog, show_error,
};
pub use error::WinError;
pub use file_move::{long_form, move_new};
pub use footprint::{
    Footprint, PRINT_SCREEN, STARTUP, SystemSetting, registry_footprint, snapshot,
};
pub use frame::{
    ClientRect, client_rect, extended_frame, fit_work_area, primary_scale, register_class,
    set_client_rect, show_first_time, show_without_activation, window_rect,
};
pub use graphics_ahead::{GraphicsAhead, list_graphics_ahead};
pub use hidden_window::{
    HiddenWindow, Hides, foreground_hides, hidden_window_over, hidden_window_over_any,
};
pub use instance::{
    InstanceGuard, Launch, end_instance, forward_to_running, single_instance, try_claim_instance,
    wait_for_instance_free,
};
pub use journal::{Journal, RegistryStore, RegistryType, Store, TestRegistryStore};
pub use keys::{
    DUMMY_VK, Decision, HookEvent, HotKeys, KeyCapture, KeyEvent, KeyMachine, KeyRouting,
    KeyboardHook, OverlayKey, Trigger, Watchdog, is_modifier, remove_keyboard_hooks,
};
pub use mica::{
    MICA_ALT_BACKDROP, MICA_BACKDROP, apply_mica, backdrop_type, is_theme_change, set_dark_frame,
    set_dwm_attribute,
};
pub use mouse_trail::{MOVE_HISTORY, MovePoint, MoveTrail, message_time, move_history_into};
pub use pixels::sum_rows_u16;
pub use process::{Liveness, end_programs_at, liveness, open_to_wait, wait_for_exit};
pub use recycle::{RecycleError, recycle_file};
pub use restart::{
    CrashLog, MAX_RESTARTS, RESTART_WINDOW_SECS, RestartGuard, Started, catch_panic,
    install_crash_handlers, install_crash_records, push_quoted, relaunch, relaunch_ids,
};
pub use save_failure::SaveFailure;
pub use session::{
    Away, AwayWatch, away_reason, register_session_notices, session_display_state,
    session_is_locked, session_lock, session_notice_retry,
};
pub use shell_surface::{
    ClientAreaAnimationGuard, ShellSurface, send_escape_to_shell, shell_surface_of,
    shortcut_modifiers_held, suppress_client_area_animation,
};
pub use snip_names::wide;
pub use sound::{play_capture_sound, warm_capture_sound};
pub use system::{
    AccentTextColors, ColourWatch, DisplayTargetKey, ForegroundGate, ForegroundReply,
    ForegroundReplySlot, ForegroundRequest, ForegroundToken, ForegroundTry, FullScreenCheck,
    HighContrastColors, MMCSS_TASK, NotificationState, ObservedHwnds, PriorityBoost,
    RestoreForegroundRequest, RestoreReply, RestoreReplySlot, RestoreRevoke,
    accent_color_for_theme, acrylic_allowed, active_paths, allow_foreground,
    allow_foreground_once_ready, animations_enabled, bring_to_front, class_is, create_window,
    desktop_is_interactive, display_target_for_monitor, energy_saver_on, full_screen_app_hwnd,
    full_screen_game_monitor, high_contrast_colors, invalidate_monitors_cache,
    invalidate_monitors_if_changed, is_dark_mode, is_full_screen_app, is_shell_desktop,
    local_date_time, monitor_bounds_of, monitor_info, monitors, mouse_hover_time, ocr_languages,
    open_address, opt_out_of_power_throttling, print_to_console, process_created_unix_us,
    raise_priority, recordings_folder, recordings_path, release_timer_resolution,
    restore_foreground_on_helper, scale_percent_of, screenshots_folder, set_dpi_awareness,
    show_in_folder, source_name, take_foreground, take_foreground_on_helper, theme_accent_colors,
    transparency_effects_enabled, try_foreground, videos_folder, with_mta, work_area_of,
};
#[cfg(any(test, feature = "test-support"))]
pub use system::{
    TestForegroundHelper, TestForegroundOps, TestRestoreOps, run_foreground_helper_for_test,
    run_restore_foreground_for_test,
};
pub use tray::{Tray, TrayCommand, app_icon_bitmap, bgra_header, pale_icon_pixels};
pub use wheel_sink::{WheelMessages, WheelSink, wheel_delta};

use std::sync::{Mutex, MutexGuard, PoisonError};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_QUERY_DESC, D3D11_QUERY_EVENT, ID3D11Device, ID3D11Query,
};

/// Creates an event query on `device`. A successful call can still return no query.
pub fn event_query(device: &ID3D11Device) -> windows::core::Result<Option<ID3D11Query>> {
    let desc = D3D11_QUERY_DESC {
        Query: D3D11_QUERY_EVENT,
        MiscFlags: 0,
    };
    let mut query = None;
    // SAFETY: a plain call on a live device; `query` receives the new query.
    unsafe { device.CreateQuery(&desc, Some(&mut query)) }?;
    Ok(query)
}

/// Locks `m`, also when a thread panicked while holding it: the data here stays usable.
pub(crate) fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
