//! Core: the always-running program behind `facet.exe`.
//!
//! Everything here runs on one thread, the UI thread, which owns the overlay, its renderer
//! and the frozen screen: freezing, reading the region back and painting happen here. Only
//! CPU work (encoding and saving) goes to a worker. The key hook, the hotkeys, the settings
//! watcher, the single-instance window, the clipboard's thread and the worker run on threads
//! of their own and reach this one through a channel and a wake-up message to Core's hidden
//! window.
//!
//! Flow of one capture: trigger, `desktop_is_interactive`, `freeze`, `window_snapshot`,
//! `Overlay::show`; then, when the overlay closes, `start_read` (the graphics card copies the
//! selection; later turns of the loop take it, never waiting, see [`Stage`]),
//! `copy_image_timed` (the clipboard's thread answers with `Event::Copied`), saving on the
//! worker, the sound, the "copied" toast and the corner preview.
//!
//! With a full-screen program in front (a game, a browser in F11) the overlay opens without
//! taking the focus, so the program is not minimised; its keys come from the keyboard hook,
//! which keeps them from the program while it is open. When that program also hides the
//! pointer (a game holding the mouse), nothing could be selected: its whole monitor is read
//! back right after the freeze instead, with no overlay.
//!
//! An open overlay never outlives what it was opened for: it closes as cancelled, as Esc
//! closes it, when the session locks or is disconnected, the PC goes to sleep or the display
//! changes (notices to Core's hidden window, [`windows_close_reason`]), and when its own
//! watch timer finds another window in front of it (`overlay_window::watch_step`).

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use snip_capture::{
    CaptureError, FreezeOptions, FreezeTiming, Frozen, Picture, Readback, SparePictures,
    WarmDuplication, WindowProgress, start_read,
};
use snip_draw::{Document, PictureChange};
use snip_geometry::{Bitmap, Layout, Mode, Point, Rect, Region};
use snip_ipc::{AudioChanges, AudioChoice};
use snip_output::save::Replacement;
use snip_output::{Kind, LocalTime, SaveOutcome, file_name};
use snip_render::window::transient::{HostSlot, primary_work_area};
use snip_render::window::{ShowSteps, StagedToast, Toast};
use snip_render::{
    Flattening, PreviewAction, PreviewNote, Renderer, ToastSays, ToolKeys, TrayItem, flatten,
    start_flatten_parts,
};
use snip_settings::{
    FirstRun, ImageFormat, ModeName, Notification, Reading as SettingsRead, RectangleZones,
    Screenshots, Settings, Shortcut, ToolName,
};
use snip_win::hang::{Watch, Work};
use snip_win::notification;
use snip_win::screenclip::{self, AlwaysStatus, ClipKind, ClipRequest};
use snip_win::{
    FullScreenCheck, HookEvent, HotKeys, Journal, KeyRouting, KeyboardHook, OverlayKey,
    PRINT_SCREEN, RegistryStore, STARTUP, SaveFailure, Store, SystemSetting, TestRegistryStore,
    Tray, TrayCommand, Trigger, Watchdog, WinError,
};
use tracing::{debug, error, info, info_span, warn};
use windows::Win32::Foundation::{
    HANDLE, HWND, LPARAM, LRESULT, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, EXECUTION_STATE, HPOWERNOTIFY,
    RegisterPowerSettingNotification, SetThreadExecutionState, UnregisterPowerSettingNotification,
};
use windows::Win32::System::RemoteDesktop::WTSUnRegisterSessionNotification;
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::SystemServices::GUID_SESSION_DISPLAY_STATUS;
use windows::Win32::System::Threading::{
    GetCurrentThread, INFINITE, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, GetMessageW, KillTimer, MSG, MWMO_INPUTAVAILABLE,
    MsgWaitForMultipleObjectsEx, PBT_POWERSETTINGCHANGE, PM_REMOVE, PeekMessageW, PostMessageW,
    PostQuitMessage, QS_ALLINPUT, RegisterClassExW, SetTimer, SetWindowTextW, TranslateMessage,
    WM_APP, WM_CLIPBOARDUPDATE, WM_DISPLAYCHANGE, WM_ENDSESSION, WM_INPUT, WM_MOUSEMOVE,
    WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_QUIT, WM_SETCURSOR, WM_SETTINGCHANGE, WM_TIMER,
    WM_WTSSESSION_CHANGE, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_OVERLAPPED, WTS_SESSION_UNLOCK,
};
use windows::core::{PCWSTR, w};

use crate::command::{Command, Switch, UiWindow, link_is_echo, mode_from_name, parse_command};
use crate::editor_window::{Editor, EditorOptions, EditorRequest, EditorSource, SaveInput};
use crate::frame_pacing::log_entrance_frames;
use crate::frame_trace;
use crate::idle_trim::{self, IdleTrim};
#[cfg(test)]
mod cases_tests;
mod explorer;
mod recovery;
use recovery::Offer;
use snip_win::LossAction;

use crate::notify::{
    Click, ClipNotice, Kept, KeptCaptures, Notice, Notifier, NotifierFactory, no_notifier,
    parse_launch, windows_notifier,
};
use crate::overlay_window::{
    Activation, CaptureSource, CloseReason, ExtractorOptions, FrameTurn, Overlay, OverlayResult,
    paints_first,
};
use crate::pin::{PinEvent, PinId, PinManager, PinOptions, PinRequest};
use crate::prefix_warm::PrefixWarm;
use crate::preview_window::Preview;
use crate::record_flow::{
    ALREADY_RUNNING, Ending, RECORDING_OFF, RecordOptions, RecordRefusal, RecordSelection,
    Recorder, VideoEvent,
};
use crate::text_actions::TextSink;
use crate::tool_memory::ToolMemory;
use crate::tray_menu::TrayMenuWindow;
use crate::vblank_guard;
use crate::video_helper::VideoLauncher;
use crate::warm::{self, DropReason, Warm};
use crate::watch::{Seen, SettingsWatcher};
use crate::window_copy::WindowCopyWatch;

/// The longest wait for a display to take an animation frame; past it the frame is painted
/// anyway, so an animation always ends. Displays take frames at 60 Hz or faster, so this is
/// only reached when a swap chain stops signalling.
const FRAME_WAIT_LIMIT_MS: u32 = 50;
/// A toast whose leave the loop's timed wait reached later than this is logged: a stall, not
/// the wait's usual few milliseconds.
const TOAST_LATE: Duration = Duration::from_millis(250);

/// When set, the settings file, the journal and the logs live in this folder instead of
/// `%APPDATA%\Facet` and `%LOCALAPPDATA%\Facet`. This variable and the two below are read
/// only in builds with the `test-hooks` feature ([`snip_win::test_var_os`]).
pub const DATA_DIR_VAR: &str = "SNIP_DATA_DIR";
/// When set to `1`, Core changes no Windows setting and logs what it would have changed.
#[cfg_attr(
    not(feature = "test-hooks"),
    expect(dead_code, reason = "read only with test hooks")
)]
pub(crate) const NO_SYSTEM_CHANGES_VAR: &str = "SNIP_NO_SYSTEM_CHANGES";
/// When set to a name, this copy is a test copy: Windows settings are read and changed
/// under `HKCU\Software\snip-test\<name>` ([`TestRegistryStore`]) instead of where Windows
/// keeps them, and Core runs headless ([`Options::headless`]: no key, no window, no tray,
/// no windows helper). For tests that start real `facet.exe` processes. Honoured only by
/// debug builds, and only with [`DATA_DIR_VAR`] naming a folder of its own (not the user's
/// `%LOCALAPPDATA%\Facet`, `%APPDATA%\Facet` or either `...\snip` fallback), so the test
/// store never meets the user's journal.
#[cfg_attr(
    not(all(debug_assertions, feature = "test-hooks")),
    expect(dead_code, reason = "read only by debug builds with test hooks")
)]
pub(crate) const TEST_REGISTRY_VAR: &str = "SNIP_TEST_REGISTRY";

/// The test store [`TEST_REGISTRY_VAR`] names, if it is set and not empty and
/// [`DATA_DIR_VAR`] names a data folder of its own.
#[cfg(all(debug_assertions, feature = "test-hooks"))]
pub fn test_registry() -> Option<TestRegistryStore> {
    // Says in the program's bytes that this function is in it (`snip_win::test_copy`).
    let _ = std::hint::black_box(snip_win::TEST_REGISTRY_MARKER.as_ptr());
    let tag = snip_win::test_var_os!(TEST_REGISTRY_VAR)
        .and_then(|tag| tag.into_string().ok())
        .filter(|tag| !tag.is_empty())?;
    let dir = snip_win::test_var_os!(DATA_DIR_VAR).filter(|d| !d.is_empty())?;
    let usual: Vec<PathBuf> = ["LOCALAPPDATA", "APPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .flat_map(|base| usual_folders(Path::new(&base)))
        .collect();
    (!is_one_of(Path::new(&dir), &usual)).then(|| TestRegistryStore::new(&tag))
}

/// The test store [`TEST_REGISTRY_VAR`] names: never in a release build, nor without the
/// `test-hooks` feature.
#[cfg(not(all(debug_assertions, feature = "test-hooks")))]
pub fn test_registry() -> Option<TestRegistryStore> {
    None
}

/// Include the fallback folders where earlier Facet versions could leave a journal.
fn usual_folders(base: &Path) -> [PathBuf; 2] {
    [
        snip_settings::data_dir(base),
        snip_settings::legacy_data_dir(base),
    ]
}

/// Whether `dir` is one of `folders`, without regard to case or a closing separator.
fn is_one_of(dir: &Path, folders: &[PathBuf]) -> bool {
    let plain = |p: &Path| {
        p.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    };
    let dir = plain(dir);
    folders.iter().any(|f| plain(f) == dir)
}

/// Whether [`DATA_DIR_VAR`] names a data folder of this copy's own (tests, the end-to-end
/// harness), not the user's `%LOCALAPPDATA%\Facet` (or snip's `%LOCALAPPDATA%\snip`).
fn own_data_folder() -> bool {
    let Some(dir) = snip_win::test_var_os!(DATA_DIR_VAR).filter(|d| !d.is_empty()) else {
        return false;
    };
    let usual: Vec<PathBuf> = std::env::var_os("LOCALAPPDATA")
        .map(|base| usual_folders(Path::new(&base)))
        .into_iter()
        .flatten()
        .collect();
    !is_one_of(Path::new(&dir), &usual)
}

/// Where this copy reads and changes Windows settings: the registry, or the test store
/// [`TEST_REGISTRY_VAR`] names.
pub fn system_store() -> Box<dyn Store> {
    match test_registry() {
        Some(store) => Box::new(store),
        None => Box::new(RegistryStore),
    }
}

/// Core's hidden window: it wakes the UI thread and hears that the session ends.
const CLASS: PCWSTR = w!("snip-core");
/// Posted to the hidden window: events are waiting in the channel.
const WM_SNIP_WAKE: u32 = WM_APP + 0x51;
/// The hidden window's title once Core is ready; the end-to-end harness waits for it.
const READY_TITLE: PCWSTR = w!("snip ready");
/// Where the numbers of recordings' notices start: far above any capture's, so the two
/// never share a notification's tag or a picture's name.
const CLIP_IDS: u64 = 1 << 40;
/// The number of the notification that lets Windows list Facet in its notification
/// settings ([`App::send_first_notification`]): above every capture's and recording's.
const FIRST_NOTIFICATION_ID: u64 = u64::MAX;
/// What that notification says.
const FIRST_NOTIFICATION_TITLE: &str = "Facet can now be added to priority notifications";
/// See [`FIRST_NOTIFICATION_TITLE`].
const FIRST_NOTIFICATION_LINE: &str =
    "Choose it in Windows\u{2019} settings to see its notifications during Do Not Disturb.";
/// How often a settings file that cannot be read (locked, for example) is tried again.
const SETTINGS_RETRIES: u8 = 4;
/// The wait between two such tries.
const SETTINGS_RETRY_GAP: Duration = Duration::from_millis(250);
/// The hidden window's timer that drops the duplication sessions made ahead ([`warm::LIFE`]).
const WARM_TIMER: usize = 0x534E;
/// The hidden window's timer that writes the tool last chosen into the settings file
/// ([`TOOL_WRITE_DELAY`] after the last choice).
const TOOL_TIMER: usize = 0x534F;
/// How long after the last tool choice the settings file is written: a tool click never
/// waits on the disk, and several clicks in a row write once.
const TOOL_WRITE_DELAY: Duration = Duration::from_secs(2);
/// The hidden window's timer that makes the overlay's windows for the new monitors and
/// warms them ([`App::warm_overlay`]) once the display has stopped changing.
const LAYOUT_TIMER: usize = 0x5350;
/// How long after the last display change that happens: the changes come in bursts.
const LAYOUT_SETTLE: Duration = Duration::from_secs(1);
/// The hidden window's timer that asks for the session's notices again
/// ([`App::watch_the_session`]).
const SESSION_TIMER: usize = 0x5353;
/// Wake the deferred sign-out question even when a write never returns.
const SAVE_QUESTION_TIMER: usize = 0x5358;
/// The hidden window's timer that reads a settings file once more that could not be read
/// ([`App::settings_failed`]).
const SETTINGS_TIMER: usize = 0x5354;
/// How long after the last read that failed that happens: an editor may have been writing.
const SETTINGS_SECOND_LOOK: Duration = Duration::from_secs(1);
/// The hidden window's timer that gives the renderer's memory back ([`idle_trim::DELAY`]
/// after the last drawing).
const IDLE_TRIM_TIMER: usize = 0x5352;
/// A separate id so a queued tick cannot end a new ten-second idle period early.
const DRIVER_TRIM_TIMER: usize = 0x5357;
/// The hidden window's timer that sweeps the temporary folder while Core runs
/// ([`crate::record_flow::SWEEP_EVERY`]), so its copies go after about a day even when Core
/// runs for weeks without a recording. A window timer: it never wakes a sleeping PC.
const SWEEP_TIMER: usize = 0x5356;

/// How the screen is frozen: `snip_capture::freeze_quick` in the product, with
/// the Desktop Duplication sessions made ahead when there are any (a freeze that does not
/// use them drops them) and the pointer and cleaning choices for this capture.
pub type FreezeFn = Box<
    dyn FnMut(
        &ID3D11Device,
        &Layout,
        Option<WarmDuplication>,
        FreezeOptions,
    ) -> Result<Frozen, CaptureError>,
>;

/// The notification-area icon as Core sees it: it exists while it is in the App, and
/// leaves with it ([`snip_win::Tray`] in the product).
pub trait TrayIcon {
    /// The shortcuts were paused or resumed.
    fn set_paused(&mut self, paused: bool);
}

impl TrayIcon for Tray {
    fn set_paused(&mut self, paused: bool) {
        Tray::set_paused(self, paused);
    }
}

/// Makes the tray icon: whether Core is paused, and where the icon's commands go. Swapped
/// in tests, which never create a real icon.
pub type TrayFactory =
    Box<dyn Fn(bool, Box<dyn Fn(TrayCommand)>) -> Result<Box<dyn TrayIcon>, WinError>>;

/// Starts a window of the windows helper, `facet-ui.exe <word>`: [`crate::ui_helper::start_ui_queued`] in the
/// product. Swapped in tests, which never start the helper.
pub type UiLauncher = Box<dyn Fn(UiWindow) -> Result<(), WinError>>;

/// Keeps the display on (`true`) or lets Windows' display timeout run again (`false`):
/// held while a recording runs, from its start until it has ended
/// ([`keep_display_on`] in the product). Swapped in tests.
pub type DisplayHoldFn = Box<dyn FnMut(bool)>;

/// Opens Explorer on a clip's folder with the clip selected (a recording's "Open screen
/// recordings folder"). Swapped in tests, which never open Explorer.
pub type RevealFn = Box<dyn Fn(&Path)>;

/// Puts a clip's file on the clipboard (a recording's "Copy") without waiting for it:
/// [`snip_output::copy_file_then`] in the product. Swapped in tests, which never use the
/// clipboard.
pub type CopyFileFn = Box<dyn Fn(&Path, CopyDone)>;
/// Takes the outcome of a [`CopyFileFn`], on any thread.
pub type CopyDone = Box<dyn FnOnce(Result<(), snip_output::ClipError>) + Send>;

/// The same clipboard hand-off for an early DIB and a finished picture. A test
/// replaces only the recipient, leaving the readback and reply paths intact.
enum CaptureImage {
    Bitmap(Arc<Bitmap>),
    Dib(snip_output::DibBlock, snip_output::PictureReceiver),
}

struct CopyReply {
    capture: u64,
    mailbox: Mailbox,
}

impl CopyReply {
    fn send(self, result: Result<(), snip_output::ClipError>, steps: snip_output::PlaceSteps) {
        self.mailbox.send(Event::Copied {
            capture: self.capture,
            result,
            steps,
            at: Instant::now(),
        });
    }
}

type CopyImageFn =
    Box<dyn Fn(CaptureImage, snip_output::ClipTicket, CopyReply) -> snip_output::ClipPng>;

fn copy_capture(
    image: CaptureImage,
    ticket: snip_output::ClipTicket,
    reply: CopyReply,
) -> snip_output::ClipPng {
    let done = move |result, steps| reply.send(result, steps);
    match image {
        CaptureImage::Bitmap(bitmap) => snip_output::copy_image_timed(bitmap, ticket, done),
        CaptureImage::Dib(block, later) => snip_output::copy_dib_timed(block, later, ticket, done),
    }
}

/// The folder an earlier run of Core left in the data folder `data_dir`: its `logs` folder
/// (every run makes one). Look before this run starts its log, which makes the folder: a
/// copy that ran but never wrote its settings file counts as an existing install, never as a fresh one.
pub fn ran_before(data_dir: &Path) -> bool {
    data_dir.join("logs").is_dir()
}

/// What [`App::start_with`] sets up. [`Options::core`] is the real program;
/// [`Options::headless`] leaves out everything that touches the desktop, for tests.
pub struct Options {
    /// Install the keyboard hook, its watchdog and the hotkeys.
    pub keys: bool,
    /// Make the overlay's windows and the renderer, so triggers capture and the preview shows.
    /// Without them a trigger is counted and goes no further; nothing touches the clipboard.
    pub windows: bool,
    /// Where Windows settings are changed: the registry in the product.
    pub store: Box<dyn Store>,
    /// Change Windows settings in `store`. When false, Core logs what it would change.
    pub system_changes: bool,
    /// How the screen is frozen.
    pub freeze: FreezeFn,
    /// How the tray icon is made, while `general.tray_icon` is on.
    pub tray: TrayFactory,
    /// Core ran in this data folder before ([`ran_before`], looked at before this run's log
    /// started). With no settings file, it decides between a fresh install and an existing
    /// one.
    pub ran_before: bool,
    /// Start the first-run page while first run is not done. Off for a start after a
    /// crash, which shows nothing.
    pub first_run_page: bool,
    /// How the windows helper's windows are started.
    pub ui: UiLauncher,
    /// How the Windows notification after a capture is shown; without
    /// one, the corner card shows whatever `[screenshots] notification` says.
    pub notifier: NotifierFactory,
    /// How the recording helper, `facet-video.exe`, is started.
    pub video: VideoLauncher,
    /// Core's pipe name: the helper's own pipe is named after it
    /// ([`snip_ipc::video_pipe_name`]).
    pub core_pipe: String,
    /// How a recording's folder button shows the clip in Explorer.
    pub reveal: RevealFn,
    /// How a recording's Copy button puts the clip's file on the clipboard.
    pub copy_file: CopyFileFn,
    /// How the display is kept on while a recording runs.
    pub display_hold: DisplayHoldFn,
    /// Reads whether a full-screen app or game is in front
    /// ([`snip_win::full_screen_game_monitor`] in the product; [`no_full_screen`] in tests,
    /// so what the user has in front never changes what a test sees).
    pub full_screen_check: fn() -> FullScreenCheck,
    /// Reads whether the session is locked ([`snip_win::session_lock`] in the
    /// product; never in tests, which may run while it is); `None` when Windows cannot tell.
    pub session_locked: fn() -> Option<bool>,
    /// Asks Windows for the lock and unlock notices of a window
    /// ([`snip_win::register_session_notices`]); it can fail early after a sign-in.
    pub session_notices: fn(HWND) -> Result<(), WinError>,
}

/// Nothing full-screen in front: the desktop, as [`Options::headless`] sees it.
pub(crate) fn no_full_screen() -> FullScreenCheck {
    FullScreenCheck {
        state: snip_win::NotificationState::AcceptsNotifications,
        covers_monitor: false,
        pointer_hidden: false,
        pointer_clipped: false,
        non_game_app: false,
        foreground: None,
        monitor: None,
    }
}

impl Options {
    /// The real program: keys, windows, the registry, the real capture, the real windows
    /// helper. Windows settings are left alone when `SNIP_NO_SYSTEM_CHANGES=1`. The caller
    /// sets `ran_before` (from [`ran_before`]) and, after a crash, `first_run_page`.
    ///
    /// A test copy ([`TEST_REGISTRY_VAR`]) gets [`Options::headless`] over its test store.
    pub fn core() -> Options {
        let skip = snip_win::test_var_os!(NO_SYSTEM_CHANGES_VAR).is_some_and(|v| v == "1");
        if let Some(store) = test_registry() {
            let mut options = Options::headless(Box::new(store));
            options.system_changes = !skip;
            // The end-to-end copy runs on the real desktop, games included: it reads the
            // real window in front, as the program does.
            options.full_screen_check = snip_win::full_screen_game_monitor;
            return options;
        }
        Options {
            keys: true,
            windows: true,
            store: Box::new(RegistryStore),
            system_changes: !skip,
            freeze: Box::new(snip_capture::freeze_quick),
            tray: Box::new(|paused, on| Ok(Box::new(Tray::show(paused, on)?))),
            ran_before: false,
            first_run_page: true,
            ui: Box::new(crate::ui_helper::start_ui_queued),
            // A copy with a data folder of its own (tests, the end-to-end harness) shows
            // the card: its notifications would carry the installed snip's name, and a
            // click could reach either copy.
            notifier: if own_data_folder() {
                no_notifier()
            } else {
                windows_notifier()
            },
            video: Box::new(crate::video_helper::start_video_helper),
            core_pipe: crate::ipc_server::core_pipe_name().unwrap_or_default(),
            reveal: Box::new(select_in_explorer),
            copy_file: Box::new(|path, done| snip_output::copy_file_then(path.to_path_buf(), done)),
            display_hold: Box::new(keep_display_on),
            full_screen_check: snip_win::full_screen_game_monitor,
            session_locked: snip_win::session_lock,
            session_notices: snip_win::register_session_notices,
        }
    }

    /// No hook, no hotkeys, no overlay, no capture, no clipboard, no windows helper (a
    /// window asked for is only logged), no Windows notification; Windows settings go to
    /// `store`. The settings file
    /// is still read and watched.
    pub fn headless(store: Box<dyn Store>) -> Options {
        Options {
            keys: false,
            windows: false,
            store,
            system_changes: true,
            freeze: Box::new(|_, _, _, _| Err(CaptureError::Unsupported)),
            tray: Box::new(|_, _| {
                Err(WinError::new(
                    "tray: none in this run",
                    windows::Win32::Foundation::E_FAIL.0,
                ))
            }),
            ran_before: false,
            first_run_page: true,
            ui: Box::new(|window| {
                info!(?window, "facet-ui: not started in this run");
                Ok(())
            }),
            notifier: no_notifier(),
            video: Box::new(|_| {
                info!("facet-video: not started in this run");
                Err(WinError::new(
                    "facet-video: none in this run",
                    windows::Win32::Foundation::E_FAIL.0,
                ))
            }),
            core_pipe: String::new(),
            reveal: Box::new(|_| info!("explorer: not opened in this run")),
            copy_file: Box::new(|_, done| {
                info!("clipboard: not used in this run");
                done(Ok(()));
            }),
            display_hold: Box::new(|on| info!(on, "display: not held in this run")),
            full_screen_check: no_full_screen,
            session_locked: || Some(false),
            session_notices: snip_win::register_session_notices,
        }
    }
}

/// Something another thread asks of the UI thread.
enum Event {
    /// A binding fired; with the moment the keyboard hook's callback saw its key, when it
    /// came through the hook ([`HookEvent::Trigger`]).
    Trigger(Trigger, Option<Instant>),
    /// A key Windows can also deliver via an ms-screenclip link.
    ScreenClip(Shortcut, Trigger, Instant),
    /// An instant copy with the clipboard ticket and time from key-down.
    InstantCapture(InstantRequest, Instant),
    /// A key for an overlay open without the focus, from the keyboard hook.
    OverlayKey(OverlayKey),
    /// The open overlay's activation changed (`Unfocused` <-> `Focused`, e.g. cursor-trap
    /// breakout or focus fallback): re-sync the keyboard hook's key routing immediately.
    OverlayActivationChanged,
    /// The screenshot key's modifiers started (`true`) or stopped being held alone, from
    /// the keyboard hook ([`HookEvent::Prefix`]).
    Prefix(bool),
    /// Alt+PrtScn went to Windows, which copies the active window; the keyboard hook saw it
    /// at the [`Instant`] ([`HookEvent::WindowCopy`]).
    WindowCopy(Instant),
    /// The clipboard changed (`WM_CLIPBOARDUPDATE`), heard only while the Alt+PrtScn toast
    /// can show (`App::sync_clipboard_listener`).
    ClipboardChanged,
    /// The session locked, the PC sleeps, the display changed...: an open overlay closes,
    /// and the duplication sessions made ahead go.
    CloseOverlay(CloseReason),
    /// The session locked or was disconnected, the PC is going to sleep or the display
    /// turned off (named for the log): a recording under way stops and keeps its file, a
    /// countdown is discarded.
    StopRecording(&'static str),
    /// The session display is on, including the first notice at registration.
    DisplayOn,
    /// The session unlocked.
    Unlocked,
    /// The session reconnected or the computer woke up.
    Back(CloseReason),
    Args(Vec<String>),
    /// A click or a menu choice of the tray icon.
    Tray(TrayCommand),
    /// A row picked in snip's tray menu, the menu already hidden.
    TrayMenu(TrayCommand),
    /// Settings read and parsed off the UI thread after flushing pending Core writes
    /// (`None` when an off-thread reload aborted or failed to read/parse).
    SettingsLoaded(SettingsLook),
    /// The same from the second look at a file that could not be read ([`SETTINGS_TIMER`]).
    SettingsRechecked(SettingsLook),
    SettingsRetry,
    /// With the delay's number: one cancelled as its time was up starts nothing.
    DelayOver(Option<ModeName>, u64),
    Saved {
        capture: u64,
        outcome: SaveOutcome,
        /// The window can be queried while the reply is queued or being handled.
        _reply: CountedWork,
    },
    /// End a pin's wait for the PNG shared by a capture's failed save.
    PinPngFailed(PinId),
    Preview {
        capture: u64,
        ticket: Option<u64>,
        action: PreviewAction,
    },
    /// A recording's corner card ended with `action`.
    ClipCard {
        id: u64,
        action: PreviewAction,
    },
    /// The clipboard's thread placed the picture of `capture` (or could not), at `at`.
    Copied {
        capture: u64,
        result: Result<(), snip_output::ClipError>,
        steps: snip_output::PlaceSteps,
        at: Instant,
    },
    /// A click on a Windows notification, with the arguments of the part clicked; from a
    /// COM thread.
    Notification(String),
    /// This notice did not go to Windows ([`crate::notify::RefusedSink`]).
    NotificationReturned(Notice),
    /// Windows asked to end the session while editors have unsaved edits: each is asked.
    AskUnsaved,
    /// A text recognition the overlay started has finished ([`Mailbox::text_sink`]).
    TextDone(snip_ocr::Done),
    /// A closure to run on the App, from [`AppHandle`].
    Call(Box<dyn FnOnce(&mut App) + Send>),
    /// The recording helper exited, or answered a request ([`Recorder`]).
    Video(VideoEvent),
}

/// Hands events to the UI thread from any thread.
#[derive(Clone)]
struct Mailbox {
    tx: Sender<Event>,
    /// Core's hidden window, as a number so it can cross threads.
    hwnd: isize,
    watch: Watch,
}

impl Mailbox {
    fn send(&self, event: Event) {
        let _ = self.deliver(event);
    }

    /// Wakes the UI thread with no event, from any thread: the loop then looks again at what
    /// it waits for (a read back's copy, [`App::run`]).
    fn waker(&self) -> snip_win::Wake {
        let hwnd = self.hwnd;
        Arc::new(move || {
            // SAFETY: posting to a window handle is safe even when the window is gone.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(hwnd as *mut _)),
                    WM_SNIP_WAKE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        })
    }

    /// [`Mailbox::send`]; false when the App is gone and the event was dropped.
    fn deliver(&self, event: Event) -> bool {
        if self.tx.send(event).is_err() {
            return false;
        }
        self.watch.requested();
        // SAFETY: posting to a window handle is safe even when the window is gone.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_SNIP_WAKE,
                WPARAM(0),
                LPARAM(0),
            )
        };
        true
    }

    /// Where the overlay's recognition results go: from the recognition thread to the UI
    /// thread as [`Event::TextDone`], as the worker's saves come back.
    fn text_sink(&self) -> TextSink {
        let mailbox = self.clone();
        TextSink::new(move |done| mailbox.send(Event::TextDone(done)))
    }
}

/// How long [`AppHandle::call`] waits for the UI thread to take a closure up: under the
/// 5 s that `facet.exe` waits for an answer, so it hears that Core is busy.
pub(crate) const CALL_WAIT: Duration = Duration::from_secs(4);
/// The states of a closure [`AppHandle::call`] hands over.
const CALL_WAITING: u8 = 0;
const CALL_RUNNING: u8 = 1;
const CALL_GIVEN_UP: u8 = 2;

/// Longest an off-thread settings reload waits for pending Core writes to flush to disk.
const SETTINGS_FLUSH_WAIT: Duration = Duration::from_secs(2);
/// Maximum write-generation re-read loops if Core writes again mid-reload.
pub(crate) const SETTINGS_GEN_RETRIES: u8 = 4;

/// Flushes pending Core writes and reads + parses the settings file off Core's UI thread.
#[derive(Clone)]
pub(crate) struct SettingsReloader {
    path: PathBuf,
    flusher: snip_settings::Flusher,
    write_gen: Arc<AtomicU64>,
    looks: Arc<AtomicU64>,
}

/// One look at the settings file.
pub(crate) struct SettingsLook {
    /// How many settings Core had written when it began.
    write_gen: u64,
    /// Its number among all looks, whoever takes them: an older one that comes back late,
    /// failed or not, is not used ([`App::is_newest_look`]).
    order: u64,
    found: SettingsFound,
}

enum SettingsFound {
    Good(Box<SettingsRead>, Arc<str>),
    /// There is no file.
    Missing,
    /// It is there, or may be, and cannot be read or is no settings file.
    Failed,
}

impl SettingsFound {
    fn error(e: &std::io::Error) -> SettingsFound {
        if e.kind() == std::io::ErrorKind::NotFound {
            SettingsFound::Missing
        } else {
            SettingsFound::Failed
        }
    }
}

impl SettingsReloader {
    /// Waits for pending Core writes (in steps of [`SETTINGS_FLUSH_WAIT`]), then reads and parses
    /// `settings.toml` with retries on transient I/O errors. The look tells Core's UI thread
    /// whether a later `write_setting` or a later look overtook it. A watcher skips a
    /// read when stopped or when only a neighbouring file changed.
    fn load(&self, mut watching: Option<(&AtomicBool, &mut Seen)>) -> Option<SettingsLook> {
        let stop = watching.as_ref().map(|(stop, _)| *stop);
        let mut gen_tries = 0u8;
        let mut io_retries = 0u8;
        loop {
            if stop.is_some_and(|s| s.load(Ordering::Acquire)) {
                return None;
            }
            let write_gen = self.write_gen.load(Ordering::Acquire);
            let order = self.looks.fetch_add(1, Ordering::AcqRel);
            // A slow disk holds the reload back, never drops it: it waits on, looking
            // at `stop` (Core's exit) between waits.
            if !self.flusher.flush_within(SETTINGS_FLUSH_WAIT) {
                warn!("settings: still waiting for pending writes before reload");
                continue;
            }
            let read = std::fs::read_to_string(&self.path).map(Arc::<str>::from);
            if let Some((_, seen)) = &mut watching
                && self.write_gen.load(Ordering::Acquire) == write_gen
                && seen.unchanged(order, write_gen, &read)
            {
                return None;
            }
            let found = match &read {
                Ok(text) => match snip_settings::read(text) {
                    Ok(reading) => {
                        if self.write_gen.load(Ordering::Acquire) != write_gen
                            && gen_tries < SETTINGS_GEN_RETRIES
                        {
                            gen_tries += 1;
                            continue;
                        }
                        SettingsFound::Good(Box::new(reading), Arc::clone(text))
                    }
                    Err(e) => {
                        warn!(
                            problem = settings_problem(&e),
                            "settings: the last good settings stay"
                        );
                        SettingsFound::Failed
                    }
                },
                Err(e) => {
                    warn!("settings: cannot read the file ({e}); the last good settings stay");
                    if io_retries < SETTINGS_RETRIES
                        && e.kind() != std::io::ErrorKind::NotFound
                        && !stop.is_some_and(|s| s.load(Ordering::Acquire))
                    {
                        io_retries += 1;
                        if let Some(stop) = stop {
                            crate::watch::wait_for_retry(stop, SETTINGS_RETRY_GAP);
                        } else {
                            std::thread::sleep(SETTINGS_RETRY_GAP);
                        }
                        continue;
                    }
                    SettingsFound::error(e)
                }
            };
            if let Some((_, seen)) = watching {
                seen.remember(order, write_gen, read);
            }
            return Some(SettingsLook {
                write_gen,
                order,
                found,
            });
        }
    }
}

/// Runs closures on Core's UI thread, where the [`App`] lives, from any other thread (the
/// pipe's connections). Cloneable; it does not keep the App alive.
#[derive(Clone)]
pub struct AppHandle {
    mailbox: Mailbox,
    reloader: SettingsReloader,
}

impl AppHandle {
    /// Flushes pending Core writes and reads + parses the settings file on the caller's
    /// thread (off Core's UI thread).
    pub(crate) fn reload_settings_off_thread(&self) -> Option<SettingsLook> {
        self.reloader.load(None)
    }
    /// Runs `f` on the App at the UI thread's next turn and returns its result; `None` once
    /// Core is shutting down (the App is gone, or goes before it runs `f`), or when the UI
    /// thread has not got to `f` within [`CALL_WAIT`] (a modal dialog runs its own loop, for
    /// example): `f` then never runs. Never call it on the UI thread itself.
    pub fn call<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut App) -> R + Send + 'static,
    ) -> Option<R> {
        self.call_within(f, CALL_WAIT)
    }

    /// [`AppHandle::call`], giving up after `wait`. Once `f` has started it is waited for,
    /// so a request either runs and is answered or does not run at all.
    pub fn call_within<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut App) -> R + Send + 'static,
        wait: Duration,
    ) -> Option<R> {
        let state = Arc::new(AtomicU8::new(CALL_WAITING));
        let job_state = Arc::clone(&state);
        let (tx, rx) = mpsc::sync_channel(1);
        let job = Box::new(move |app: &mut App| {
            let start = job_state.compare_exchange(
                CALL_WAITING,
                CALL_RUNNING,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            if start.is_ok() {
                let _ = tx.send(f(app));
            }
        });
        if !self.mailbox.deliver(Event::Call(job)) {
            return None;
        }
        // An App dropped with the job still queued drops the job, and `tx` with it.
        match rx.recv_timeout(wait) {
            Ok(r) => Some(r),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => {
                let gave_up = state.compare_exchange(
                    CALL_WAITING,
                    CALL_GIVEN_UP,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                match gave_up {
                    Ok(_) => None,
                    // It started meanwhile: its result is moments away.
                    Err(_) => rx.recv().ok(),
                }
            }
        }
    }

    /// Runs `f` on the App at the UI thread's next turn, without waiting for it; false once
    /// the App is gone.
    pub(crate) fn post(&self, f: impl FnOnce(&mut App) + Send + 'static) -> bool {
        self.mailbox.deliver(Event::Call(Box::new(f)))
    }
}

/// The hook posts to the UI thread without waiting for it. Instant copies also
/// read the sequence number here, without opening or locking the clipboard.
fn hook_sink(mb: Mailbox) -> impl Fn(HookEvent) + Send + 'static {
    move |e| mb.send(hook_event(e, snip_output::clipboard_number))
}

fn hook_event(e: HookEvent, sequence: impl FnOnce() -> u32) -> Event {
    let instant =
        |window, seen| Event::InstantCapture(InstantRequest::new(window, sequence()), seen);
    match e {
        HookEvent::WindowCapture(hwnd, seen) => instant(Some(hwnd), seen),
        HookEvent::Trigger(Trigger::FullScreenNow, seen) => instant(None, seen),
        HookEvent::Trigger(Trigger::WindowNow, seen) => instant(Some(0), seen),
        HookEvent::Trigger(t, seen) => Event::Trigger(t, Some(seen)),
        HookEvent::ScreenClip(key, t, seen) => Event::ScreenClip(key, t, seen),
        HookEvent::Key(k) => Event::OverlayKey(k),
        HookEvent::Prefix(held) => Event::Prefix(held),
        HookEvent::WindowCopy(seen) => Event::WindowCopy(seen),
    }
}

/// The Windows settings Core has changed, and where they are changed.
struct System {
    journal: Option<Journal>,
    store: Box<dyn Store>,
    apply: bool,
    /// Tell the shell when link associations change: only with the real desktop.
    notify_shell: bool,
    /// The exit work has run.
    exited: bool,
}

impl System {
    fn apply_choices(&mut self, settings: &Settings, paused: bool) -> Option<AlwaysStatus> {
        let links = settings.shortcuts.always_win_shift_s;
        let notices = settings.screenshots.notification == Notification::Windows;
        let startup = settings.general.start_at_sign_in;
        let print_screen = settings.shortcuts.take_print_screen && !paused;
        let exe = (links || notices || startup).then(std::env::current_exe);
        if self.apply
            && let Some(journal) = self.journal.as_mut()
            && exe.as_ref().is_some_and(Result::is_ok)
            && let Err(e) = journal.record_first_start(
                self.store.as_ref(),
                links,
                notices,
                startup,
                print_screen,
            )
        {
            error!("Windows settings not changed: {e}");
            return links.then(|| AlwaysStatus::Failed(e.to_string()));
        }
        // The shared Print Screen value follows the durable checkpoint immediately.
        if print_screen {
            self.set(&PRINT_SCREEN, "0");
        } else {
            self.restore(&PRINT_SCREEN);
        }
        let always = self.screenclip(links);
        self.notification(notices);
        match exe.filter(|_| startup) {
            Some(Ok(exe)) => self.set(&STARTUP, &format!("\"{}\"", exe.display())),
            Some(Err(e)) => warn!("startup entry: the program's path is unknown: {e}"),
            None => self.restore(&STARTUP),
        }
        always
    }

    fn pending(&self, id: &str) -> bool {
        self.journal
            .as_ref()
            .is_some_and(|j| j.recorded(id).is_some())
    }

    /// Makes `s` hold `data`, recording the old value first.
    fn set(&mut self, s: &SystemSetting, data: &str) {
        // A first change needs the original even if it matches. The
        // journal will read and verify it, so do not query it here too.
        if self.pending(s.id) && self.store.read(s.key, s.value).as_deref() == Some(data) {
            return;
        }
        if !self.apply {
            info!(
                id = s.id,
                "no system changes: would set {}\\{}", s.key, s.value
            );
            return;
        }
        let Some(journal) = self.journal.as_mut() else {
            warn!(id = s.id, "no journal: the setting is left alone");
            return;
        };
        match journal.change(self.store.as_mut(), s.id, s.key, s.value, Some(data)) {
            Ok(()) => info!(id = s.id, "Windows setting changed"),
            Err(e) => error!(id = s.id, "Windows setting not changed: {e}"),
        }
    }

    /// Puts `s` back as it was before Core changed it.
    fn restore(&mut self, s: &SystemSetting) {
        if !self.pending(s.id) {
            return;
        }
        if !self.apply {
            info!(
                id = s.id,
                "no system changes: would restore {}\\{}", s.key, s.value
            );
            return;
        }
        let Some(journal) = self.journal.as_mut() else {
            return;
        };
        match journal.restore(self.store.as_mut(), s.id) {
            Ok(()) => info!(id = s.id, "Windows setting restored"),
            Err(e) => error!(id = s.id, "Windows setting not restored: {e}"),
        }
    }

    /// Makes snip's handler of `ms-screenclip:` links registered when `on` and
    /// gone otherwise, through the journal. Where the switch stands afterwards, or `None`
    /// when nothing was looked at: off with nothing recorded, no system changes, no journal.
    fn screenclip(&mut self, on: bool) -> Option<AlwaysStatus> {
        if !on && !screenclip::journal_ids().any(|id| self.pending(id)) {
            return None;
        }
        if !self.apply {
            info!(
                on,
                "no system changes: would switch Facet's ms-screenclip handler"
            );
            return None;
        }
        let Some(journal) = self.journal.as_mut() else {
            warn!("no journal: Facet's ms-screenclip handler is left alone");
            return None;
        };
        let was = screenclip::is_registered(self.store.as_ref());
        let status = if on {
            match std::env::current_exe() {
                Ok(exe) => {
                    screenclip::enable(journal, self.store.as_mut(), &exe.display().to_string())
                }
                Err(e) => {
                    AlwaysStatus::Failed(format!("the program\u{2019}s path is unknown: {e}"))
                }
            }
        } else {
            screenclip::disable(journal, self.store.as_mut())
        };
        if self.notify_shell && was != screenclip::is_registered(self.store.as_ref()) {
            screenclip::associations_changed();
        }
        match &status {
            AlwaysStatus::Failed(why) => error!(on, "ms-screenclip handler: {why}"),
            s => info!(on, status = %s, "ms-screenclip handler"),
        }
        Some(status)
    }

    /// Makes snip's notification activator registered when `on` and gone
    /// otherwise, through the journal: Windows starts snip with it for a click on a
    /// notification while Core is not running. Nothing without system changes or a journal,
    /// or when off with nothing recorded.
    fn notification(&mut self, on: bool) {
        if !on && !notification::journal_ids().any(|id| self.pending(id)) {
            return;
        }
        if !self.apply {
            info!(
                on,
                "no system changes: would switch the notification's activator"
            );
            return;
        }
        let Some(journal) = self.journal.as_mut() else {
            warn!("no journal: the notification's activator is left alone");
            return;
        };
        let done = if on {
            match std::env::current_exe() {
                Ok(exe) => {
                    notification::enable(journal, self.store.as_mut(), &exe.display().to_string())
                }
                Err(e) => Err(format!("the program's path is unknown: {e}")),
            }
        } else {
            notification::disable(journal, self.store.as_mut())
        };
        match done {
            Ok(()) => info!(on, "notification activator"),
            Err(why) => error!(on, "notification activator: {why}"),
        }
    }

    /// The work on exit and at the end of the session: the clipboard's delayed formats are
    /// rendered. No Windows setting is restored (while Core is not running, PrtScn
    /// stays as Core set it until the next start, and the startup entry is what starts Core
    /// at the next sign-in). A setting goes back only when the user turns its switch off, or
    /// at uninstall.
    /// `limit` is the session's end's: a clipboard that does not answer holds nothing else up.
    fn exit(&mut self, limit: Option<Duration>) {
        if std::mem::replace(&mut self.exited, true) {
            return;
        }
        match limit {
            None => {
                if !snip_output::flush_clipboard() {
                    warn!("exit: the clipboard may lose a pending copy or its PNG");
                }
            }
            Some(limit) => {
                if !snip_output::flush_clipboard_within(limit) {
                    warn!("session end: the clipboard may lose its PNG");
                }
            }
        }
    }
}

thread_local! {
    /// The system changes of the App on this thread, for the hidden window's end of session.
    static SYSTEM: RefCell<Option<Rc<RefCell<System>>>> = const { RefCell::new(None) };
    /// The mailbox of the App on this thread, for the hidden window's session, power and
    /// display notices.
    static MAILBOX: RefCell<Option<Mailbox>> = const { RefCell::new(None) };
    /// The settings writer of the App on this thread, for the hidden window's end of session.
    static SETTINGS_FLUSH: RefCell<Option<snip_settings::Flusher>> = const { RefCell::new(None) };
    /// The saves under way of the App and the editors on this thread, for the hidden window's
    /// end of session.
    static SAVES: Arc<UnderWay> = Arc::default();
    /// Only the UI thread can settle these. WM_ENDSESSION must never wait for them.
    static SAVE_REPLIES: Arc<UnderWay> = Arc::default();
    /// Pictures still on their way to a window. An update waits for these too,
    /// but session end cannot wait for callbacks on its own thread.
    static PICTURES: Arc<UnderWay> = Arc::default();
    /// The Open with change under way. Quit and session end wait for it, each for a time.
    static OPEN_WITH: Arc<UnderWay> = Arc::default();
    /// Where the notifier's notices wait, for the hidden window's lock messages.
    static NOTICE_GATE: RefCell<Option<Arc<crate::notify::Gate>>> = const { RefCell::new(None) };
    /// Where the picture of the capture whose block is on the clipboard goes for its PNG
    /// ([`ClipFeed::handed`]), for the hidden window's end of session.
    static DUE_PICTURE: RefCell<std::rc::Weak<DuePicture>> = const { RefCell::new(std::rc::Weak::new()) };
    /// Unsaved pictures plus a blocker for capture work awaiting its outcome,
    /// for the hidden window's WM_QUERYENDSESSION.
    static UNSAVED_EDITORS: Cell<usize> = const { Cell::new(0) };
    /// Whether the hidden window holds the end of the session back.
    static END_BLOCK: Cell<EndBlock> = Cell::default();
}

fn post(events: impl IntoIterator<Item = Event>) {
    MAILBOX.with(|cell| {
        if let Ok(slot) = cell.try_borrow()
            && let Some(mailbox) = slot.as_ref()
        {
            events.into_iter().for_each(|event| mailbox.send(event));
        }
    });
}

/// Window procedures can run inside another message loop, without a borrow of App.
fn with_window_watch(f: impl FnOnce(&Watch)) {
    MAILBOX.with(|cell| {
        if let Ok(slot) = cell.try_borrow()
            && let Some(mailbox) = slot.as_ref()
        {
            f(&mailbox.watch);
        }
    });
}

/// A window noticed a device loss before the other windows could follow it.
pub(crate) fn rebuilding_device() {
    with_window_watch(|watch| watch.working(Work::DEVICE));
}

/// The keyboard hook's two routing switches, as Core uses them (see [`RoutingState`]).
trait RouteKeys {
    /// The overlay's keys routed to Core.
    fn set(&self, on: bool);
    /// Only Esc taken (a recording's countdown).
    fn set_escape_only(&self, on: bool);
}

impl RouteKeys for KeyRouting {
    fn set(&self, on: bool) {
        KeyRouting::set(self, on);
    }

    fn set_escape_only(&self, on: bool) {
        KeyRouting::set_escape_only(self, on);
    }
}

/// Where Core last set the hook's routing switches. A new hook starts with both off
/// ([`RoutingState::reset`]), and the Esc-only switch counts as set only once a hook took it,
/// so a hook installed later (during a countdown too) is set again.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RoutingState {
    /// The overlay's keys.
    keys: bool,
    /// Esc only.
    escape: bool,
}

impl RoutingState {
    /// The hook went or was replaced: nothing is routed by the new one yet.
    fn reset(&mut self) {
        *self = RoutingState::default();
    }

    /// Sets `routing`'s switches to `keys` and `escape` where they changed. Returns true
    /// when the overlay's keys are wanted but there is no hook to route them.
    fn sync(&mut self, routing: Option<&dyn RouteKeys>, keys: bool, escape: bool) -> bool {
        if escape != self.escape
            && let Some(r) = routing
        {
            r.set_escape_only(escape);
            self.escape = escape;
        }
        if keys == self.keys {
            return false;
        }
        self.keys = keys;
        match routing {
            Some(r) => {
                r.set(keys);
                false
            }
            None => keys,
        }
    }
}

/// The key listeners.
#[derive(Default)]
struct Keys {
    hook: Option<Arc<Mutex<KeyboardHook>>>,
    /// The hook's switch for the overlay's keys, used without locking the hook.
    routing: Option<KeyRouting>,
    watchdog: Option<Watchdog>,
    /// The bindings the hook is installed for; none when it is not (a hook that could not
    /// be installed is tried again at the next change of keys).
    hooked: Bindings,
    /// The registered hotkeys, each on its own, so one can change without the others.
    hotkeys: Vec<HotKey>,
}

impl Keys {
    /// Drops the hook, its watchdog first: the watchdog holds the hook.
    fn drop_hook(&mut self) {
        self.watchdog = None;
        self.routing = None;
        self.hook = None;
        self.hooked = Vec::new();
    }

    /// The shortcuts that could not be registered because another program holds them.
    fn failed(&self) -> Vec<Shortcut> {
        self.hotkeys
            .iter()
            .filter(|h| h.held.is_none())
            .map(|h| h.shortcut)
            .collect()
    }
}

impl Drop for Keys {
    fn drop(&mut self) {
        self.drop_hook();
        self.hotkeys.clear();
    }
}

/// One registered hotkey (`RegisterHotKey`): a user's extra key.
struct HotKey {
    shortcut: Shortcut,
    trigger: Trigger,
    /// The registration; `None` when another program holds the key.
    held: Option<HotKeys>,
}

/// What [`App::apply`] did with new settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// The shortcuts another program holds, so they could not be registered; the others
    /// were. The settings window shows them (`Reply::Status`).
    pub failed_shortcuts: Vec<Shortcut>,
    /// A capture was under way: the settings wait for its end and are applied then.
    pub deferred: bool,
}

/// Where a picture is saved.
enum SaveTarget {
    /// In `folder`, under `name` or the first free numbered form of it.
    Auto { folder: PathBuf, name: String },
    /// Exactly here, replacing a file (the Save as dialog asked first).
    Exact(Replacement),
}

struct SaveJob {
    capture: u64,
    picture: SavePicture,
    target: SaveTarget,
    /// A pinned capture's pin, saved as PNG: it takes the file's bytes as its own PNG as
    /// soon as they are encoded, before the file is written, instead of encoding the same
    /// picture again ([`App::pin_png_made`]).
    pin: Option<PinId>,
}

enum SavePicture {
    /// An older notification may still be compressing or need a PNG decoded.
    Notification(crate::notify::Picture, ImageFormat),
    Encode(Arc<Bitmap>, ImageFormat),
    /// A pin already has a file-quality PNG. Only JPEG needs decoding.
    Pin(Arc<Vec<u8>>, ImageFormat),
}

impl SavePicture {
    fn notification(kept: &Kept, format: ImageFormat) -> Self {
        Self::Notification(kept.picture(), format)
    }

    fn format(&self) -> ImageFormat {
        match self {
            Self::Notification(_, f) | Self::Encode(_, f) | Self::Pin(_, f) => *f,
        }
    }
}

/// How many jobs of one kind are still in progress.
#[derive(Default)]
struct UnderWay {
    count: Mutex<usize>,
    none_left: Condvar,
}

impl UnderWay {
    fn busy(&self) -> bool {
        self.count.try_lock().map_or(true, |n| *n != 0)
    }

    fn change(&self, by: impl FnOnce(usize) -> usize) {
        let mut count = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        *count = by(*count);
        if *count == 0 {
            self.none_left.notify_all();
        }
    }

    /// Waits until none is left, at most `limit`. How many are.
    fn wait(&self, limit: Duration) -> usize {
        let count = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        let (count, _) = self
            .none_left
            .wait_timeout_while(count, limit, |count| *count > 0)
            .unwrap_or_else(PoisonError::into_inner);
        *count
    }
}

/// A save or a picture on its way to a window. An update must wait for either.
pub(crate) struct CountedWork(Arc<UnderWay>);

impl CountedWork {
    pub(crate) fn save() -> Self {
        EndBlock::protect_until_refresh();
        SAVES.with(Self::start)
    }

    pub(crate) fn picture() -> Self {
        PICTURES.with(Self::start)
    }

    pub(crate) fn open_with() -> Self {
        OPEN_WITH.with(Self::start)
    }

    fn start(work: &Arc<UnderWay>) -> Self {
        work.change(|n| n + 1);
        Self(Arc::clone(work))
    }
}

impl Drop for CountedWork {
    fn drop(&mut self) {
        self.0.change(|n| n.saturating_sub(1));
    }
}

/// Copy as a file has one encoder shared by the capture screen and every editor.
/// No thread until the first request. The file is the only clipboard format and
/// always has its own name, independent of any editable or auto-saved file.
pub(crate) struct PngCopies {
    folder: PathBuf,
    place: Arc<PlacePng>,
    worker: RefCell<Option<PngWorker>>,
}

type PlacePng =
    dyn Fn(&[PathBuf], snip_output::ClipTicket) -> Result<(), snip_output::ClipError> + Send + Sync;

struct PngWorker {
    jobs: Sender<PngJob>,
    thread: JoinHandle<()>,
}

struct PngJob {
    name: Option<Arc<str>>,
    picture: SaveInput,
    ticket: snip_output::ClipTicket,
    done: CopyDone,
    // Updates and the bounded sign-out wait account for this file until
    // the clipboard owner answers, even if its editor has been closed.
    _work: CountedWork,
}

impl PngCopies {
    fn new(data: &Path) -> Self {
        Self {
            folder: snip_ipc::temporary_recordings_folder(data),
            place: Arc::new(snip_output::copy_files_asked),
            worker: RefCell::default(),
        }
    }

    fn start(&self) -> std::io::Result<PngWorker> {
        let (jobs, rx) = mpsc::channel::<PngJob>();
        let folder = self.folder.clone();
        let place = Arc::clone(&self.place);
        let thread = std::thread::Builder::new()
            .name("facet-copy-png".into())
            .spawn(move || {
                for job in rx {
                    let result = place_png(
                        &folder,
                        job.name.as_deref(),
                        job.picture,
                        job.ticket,
                        &*place,
                    );
                    (job.done)(result);
                }
            })?;
        Ok(PngWorker { jobs, thread })
    }

    pub(crate) fn copy(
        &self,
        picture: Arc<Bitmap>,
        ticket: snip_output::ClipTicket,
        done: CopyDone,
    ) {
        self.request(None, ticket, done)(SaveInput::Ready(picture));
    }

    /// Reserve the worker and the ticket at the click. The sender keeps
    /// the encoder running through Quit until the picture arrives.
    pub(crate) fn request(
        &self,
        name: Option<Arc<str>>,
        ticket: snip_output::ClipTicket,
        done: CopyDone,
    ) -> impl FnOnce(SaveInput) + Send + 'static + use<> {
        let mut worker = self.worker.borrow_mut();
        if worker
            .as_ref()
            .is_none_or(|running| running.thread.is_finished())
        {
            *worker = self.start().ok();
        }
        let jobs = worker.as_ref().map(|running| running.jobs.clone());
        let work = CountedWork::save();
        move |picture| {
            let Some(jobs) = jobs else {
                done(Err(png_failure("cannot start PNG copy")));
                return;
            };
            let job = PngJob {
                name,
                picture,
                ticket,
                done,
                _work: work,
            };
            if let Err(lost) = jobs.send(job) {
                (lost.0.done)(Err(png_failure("PNG copy worker stopped")));
            }
        }
    }

    /// The clipboard owner must still be running while the last file is placed.
    fn finish(&self) {
        if let Some(worker) = self.worker.take() {
            drop(worker.jobs);
            let _ = worker.thread.join();
        }
    }
}

fn png_failure(why: &'static str) -> snip_output::ClipError {
    WinError::new(why, windows::Win32::Foundation::E_FAIL.0).into()
}

/// Pixels for a file copy can arrive after a later copy has already won.
fn png_copy_bytes(
    picture: &SaveInput,
    superseded: impl Fn() -> bool,
) -> Result<Vec<u8>, snip_output::ClipError> {
    if superseded() {
        return Err(snip_output::ClipError::Newer);
    }
    let bytes = match picture {
        SaveInput::Ready(pixels) => snip_output::encode::encode_png_fast(pixels, &superseded),
        SaveInput::Rows(rows) => rows.encode_png_fast(&superseded),
        SaveInput::Framed(output) => output
            .pixels()
            .and_then(|b| snip_output::encode::encode_png_fast(&b, &superseded)),
    };
    if superseded() {
        return Err(snip_output::ClipError::Newer);
    }
    bytes.ok_or_else(|| png_failure("cannot encode PNG copy"))
}

fn place_png(
    folder: &Path,
    source: Option<&str>,
    picture: SaveInput,
    ticket: snip_output::ClipTicket,
    place: &PlacePng,
) -> Result<(), snip_output::ClipError> {
    let name = crate::sharing::png_name(folder, source);
    let bytes = png_copy_bytes(&picture, || ticket.superseded())?;
    drop(picture);
    let file = snip_output::write_unique_tracked(folder, &name, &bytes)
        .map_err(|_| png_failure("cannot write PNG copy"))?;
    drop(bytes);
    let result = place(std::slice::from_ref(file.path()), ticket);
    // Unknown means the owner may already have published this path. Leave it
    // to the usual sweep, which protects files the clipboard still references.
    if !matches!(result, Ok(()) | Err(snip_output::ClipError::Unknown)) {
        file.remove();
    }
    result
}

fn drag_png<E>(
    folder: &Path,
    source: Option<&str>,
    png: &[u8],
    drag: impl FnOnce(&Path) -> Result<bool, E>,
) -> Result<Result<bool, E>, std::io::Error> {
    let name = crate::sharing::png_name(folder, source);
    let file = snip_output::write_unique_tracked(folder, &name, png)?;
    let result = drag(file.path());
    if !matches!(result, Ok(true)) {
        file.remove();
    }
    Ok(result)
}

/// The worker thread that encodes and saves, one picture after the other.
struct SaveWorker {
    under_way: Arc<UnderWay>,
    jobs: Option<Sender<(SaveJob, CountedWork)>>,
    thread: Option<JoinHandle<()>>,
}

impl SaveWorker {
    fn start(mailbox: Mailbox) -> Option<SaveWorker> {
        Self::start_with(move |event| mailbox.send(event))
    }

    fn start_with(post: impl Fn(Event) + Send + 'static) -> Option<SaveWorker> {
        let (tx, rx) = mpsc::channel::<(SaveJob, CountedWork)>();
        let under_way = SAVES.with(Arc::clone);
        let replies = SAVE_REPLIES.with(Arc::clone);
        let thread = std::thread::Builder::new()
            .name("snip-save".into())
            .spawn(move || {
                let mut swept = false;
                for (job, pending) in rx {
                    let started = Instant::now();
                    let format = job.picture.format();
                    // Core's crash handler must know the panic is handled. Report a
                    // normal save failure so the card keeps its picture for a retry.
                    let outcome = snip_win::catch_panic(std::panic::AssertUnwindSafe(|| {
                        save(job.picture, &job.target, job.pin, |pin, png, thumb| {
                            post(Event::Call(Box::new(move |app: &mut App| {
                                app.pin_png_made(pin, png, thumb);
                            })));
                        })
                    }))
                    .unwrap_or_else(|_| {
                        // A pin sharing this encode must not keep an action waiting.
                        // A failure after the PNG arrived leaves those bytes intact.
                        if let Some(pin) = job.pin {
                            post(Event::PinPngFailed(pin));
                        }
                        SaveOutcome::NeedsOtherFolder {
                            reason: "the saving thread could not finish this picture".into(),
                            kind: SaveFailure::Other,
                            stage: snip_output::SaveStage::Queue,
                            code: None,
                        }
                    });
                    log_save(job.capture, &job.target, format, &outcome, started);
                    if let (SaveTarget::Auto { folder, .. }, SaveOutcome::Saved(_), false) =
                        (&job.target, &outcome, swept)
                    {
                        swept = true;
                        sweep_leftover_saves(folder.clone());
                    }
                    post(Event::Saved {
                        capture: job.capture,
                        outcome,
                        _reply: CountedWork::start(&replies),
                    });
                    drop(pending);
                }
            })
            .ok()?;
        Some(SaveWorker {
            under_way,
            jobs: Some(tx),
            thread: Some(thread),
        })
    }

    fn send(slot: &mut Option<Self>, job: SaveJob, start: impl FnOnce() -> Option<Self>) -> bool {
        if slot
            .as_ref()
            .is_none_or(|worker| worker.thread.as_ref().is_some_and(JoinHandle::is_finished))
        {
            *slot = start();
        }
        slot.as_ref().is_some_and(|s| s.queue(job))
    }

    /// Whether the thread took `job`.
    fn queue(&self, job: SaveJob) -> bool {
        // A disconnected receiver drops the count along with every unstarted job.
        self.jobs.as_ref().is_some_and(|jobs| {
            jobs.send((job, CountedWork::start(&self.under_way)))
                .is_ok()
        })
    }
}

impl Drop for SaveWorker {
    fn drop(&mut self) {
        // Saves already asked for are finished first.
        self.jobs = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Removes, on a thread of its own, the temporaries that a killed or crashed Facet left in
/// the screenshots folder. After a run's first automatic save: the start pays nothing, and
/// the folder is there.
fn sweep_leftover_saves(folder: PathBuf) {
    let spawned = std::thread::Builder::new()
        .name("snip-sweep".into())
        .spawn(move || {
            // Only a process known to have ended: one that cannot be opened may still run.
            let ended = |pid| snip_win::liveness(pid) == snip_win::Liveness::Ended;
            let removed = snip_output::sweep_leftovers(&folder, &ended);
            if removed > 0 {
                info!(
                    removed,
                    "saves: temporaries left by an ended process removed"
                );
            }
        });
    if let Err(e) = spawned {
        warn!("saves: cannot start the sweep of leftovers: {e}");
    }
}

fn log_save(
    capture: u64,
    target: &SaveTarget,
    format: ImageFormat,
    outcome: &SaveOutcome,
    started: Instant,
) {
    let mode = if matches!(target, SaveTarget::Auto { .. }) {
        "auto"
    } else {
        "dialog"
    };
    let ms = ms_since(started);
    match outcome {
        SaveOutcome::Saved(_) => info!(
            capture,
            mode,
            ?format,
            ms,
            ok = true,
            "save worker finished"
        ),
        SaveOutcome::NeedsOtherFolder {
            kind, stage, code, ..
        } => {
            warn!(
                capture,
                mode,
                ?format,
                ms,
                ok = false,
                ?kind,
                ?stage,
                code,
                "save worker finished"
            );
        }
    }
}

/// A pinned capture shares its PNG with the pin before writing the file. A later
/// Save as PNG from the pin already has those bytes.
fn save(
    picture: SavePicture,
    target: &SaveTarget,
    pin: Option<PinId>,
    to_pin: impl FnOnce(PinId, Arc<Vec<u8>>, Bitmap),
) -> SaveOutcome {
    let decode_failed = |reason: &str| SaveOutcome::NeedsOtherFolder {
        reason: reason.to_owned(),
        stage: snip_output::SaveStage::Decode,
        code: None,
        kind: SaveFailure::Other,
    };
    // Finish with the worker's source before file I/O. A capture can still
    // need its own reference for Save elsewhere.
    let (bytes, format) = match picture {
        SavePicture::Notification(source, format) => {
            let Some(bitmap) = source.get() else {
                return decode_failed("the notification picture no longer decodes");
            };
            drop(source);
            (
                Arc::new(snip_output::encode_for_file(&bitmap, format)),
                format,
            )
        }
        SavePicture::Encode(bitmap, format) => {
            let bytes = Arc::new(snip_output::encode_for_file(&bitmap, format));
            if let Some(pin) = pin {
                let thumb = snip_output::drag_thumbnail(&bitmap);
                drop(bitmap);
                to_pin(pin, Arc::clone(&bytes), thumb);
            }
            (bytes, format)
        }
        SavePicture::Pin(png, ImageFormat::Png) => (png, ImageFormat::Png),
        SavePicture::Pin(png, ImageFormat::Jpg) => {
            let Some(bitmap) = snip_output::encode::decode_png(&png) else {
                return decode_failed("pin: cannot read its picture back");
            };
            drop(png);
            (
                Arc::new(snip_output::encode_for_file(&bitmap, ImageFormat::Jpg)),
                ImageFormat::Jpg,
            )
        }
    };
    // Save as replaces the file the user chose (its dialog asked); an automatic save never
    // replaces one: it takes the next free name, also when another save is just taking one.
    match target {
        SaveTarget::Auto { folder, name } => {
            snip_output::save_encoded(&bytes, folder, name, format)
        }
        SaveTarget::Exact(request) => request.write(&bytes, format),
    }
}

/// The auto-save of pinned capture `capture`, into `folder` as `name`: a PNG save makes
/// the pin's PNG too ([`SaveJob::pin`]); for a JPEG one the pin encodes its own.
fn pinned_save_job(
    capture: u64,
    bitmap: Arc<Bitmap>,
    folder: PathBuf,
    name: String,
    format: ImageFormat,
    pin: PinId,
) -> SaveJob {
    SaveJob {
        capture,
        picture: SavePicture::Encode(bitmap, format),
        target: SaveTarget::Auto { folder, name },
        pin: (format == ImageFormat::Png).then_some(pin),
    }
}

/// What became of a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyEnd {
    /// It is on the clipboard.
    Copied,
    /// Something was copied after it was asked for, and stays: no failure, nothing to say.
    Newer,
    /// It could not be put there.
    Failed,
}

impl From<&Result<(), snip_output::ClipError>> for CopyEnd {
    fn from(result: &Result<(), snip_output::ClipError>) -> CopyEnd {
        match result {
            Ok(()) => CopyEnd::Copied,
            Err(snip_output::ClipError::Newer) => CopyEnd::Newer,
            Err(_) => CopyEnd::Failed,
        }
    }
}

/// A capture while its preview shows or its save runs.
struct LastCapture {
    parts: crate::overlay_window::Retained,
    id: u64,
    bitmap: Arc<Bitmap>,
    /// Where to warn if no card can show. A forced close has its own status toast.
    warning_area: Option<Rect>,
    copy: CopyEnd,
    black: bool,
    /// Another program's window over the area hides itself from captures: its
    /// [`PreviewNote::HidesItself`].
    hidden: Option<PreviewNote>,
    /// Why the save failed, and what went wrong in words for the log.
    save_failed: Option<(SaveFailure, String)>,
    saved: Option<PathBuf>,
    saving: bool,
    preview_open: bool,
    /// Auto-save was on for this capture (not one saved with "Save as"): the preview's
    /// second line says so.
    auto_save: bool,
    /// The corner preview may show. False for an instant capture over a full-screen game,
    /// which shows the toast only.
    corner_card: bool,
    /// When the picture reached the clipboard, for the notification's log; taken by the
    /// first notification.
    copied_at: Option<Instant>,
    /// The clipboard's PNG, retained only while
    /// Windows notifications may keep it.
    clip_png: Option<snip_output::ClipPng>,
}

/// The overlay delivers a capture on release with Quick markup off, and on Copy or
/// Save as with it on (Esc delivers nothing), so an auto-save is written at capture time
/// or at copy time, of the picture as delivered: Quick markup's drawing painted in, the
/// same picture that goes to the clipboard. Later edits in the editor reach a file only
/// with its Save or Save as.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FilePlan {
    /// No file: auto-save is off (the default). The picture is on the clipboard only.
    Nothing,
    /// Save as on the Quick markup toolbar: the dialog asks where, and nothing else is
    /// written.
    AskWhere,
    /// Auto-save, into this folder, named as Snipping Tool names files.
    AutoInto(PathBuf),
    /// Auto-save is on but has nowhere to go (no Screenshots folder is known): the card
    /// says the folder is missing and offers "Save elsewhere".
    Cannot(String),
}

/// The file rule for a capture delivered with Save as (`save_as`) or not, with the
/// `auto_save` setting; `folder` (the screenshots folder) is asked for only when needed.
fn file_plan(
    save_as: bool,
    auto_save: bool,
    folder: impl FnOnce() -> Result<PathBuf, String>,
) -> FilePlan {
    if save_as {
        FilePlan::AskWhere
    } else if !auto_save {
        FilePlan::Nothing
    } else {
        match folder() {
            Ok(f) => FilePlan::AutoInto(f),
            Err(reason) => FilePlan::Cannot(reason),
        }
    }
}

/// What an editor opened from the corner card starts with.
struct EditorFrom {
    parts: crate::overlay_window::Retained,
    area: Option<Rect>,
    /// The card's picture: the one copied and saved, shared, not copied again.
    picture: Arc<Bitmap>,
    /// The file it was saved to, if it was.
    file: Option<PathBuf>,
    /// A save is still under way: the editor opens untitled at once and takes the file's
    /// name when the save ends.
    file_coming: bool,
}

/// Choosing "Mark up" or clicking the card of `last`. This is the
/// only way a PrtScn capture or a game's instant capture reaches the editor.
fn editor_from_card(last: &LastCapture) -> EditorFrom {
    EditorFrom {
        parts: last.parts.clone(),
        area: last.warning_area,
        picture: Arc::clone(&last.bitmap),
        file: last.saved.clone(),
        file_coming: last.saving && last.saved.is_none(),
    }
}

impl LastCapture {
    fn new(
        id: u64,
        bitmap: Arc<Bitmap>,
        black: bool,
        auto_save: bool,
        corner_card: bool,
    ) -> LastCapture {
        LastCapture {
            parts: None,
            id,
            bitmap,
            warning_area: Some(Rect::default()),
            copy: CopyEnd::Copied,
            black,
            hidden: None,
            save_failed: None,
            saved: None,
            saving: false,
            preview_open: false,
            auto_save,
            corner_card,
            copied_at: None,
            clip_png: None,
        }
    }

    fn kept(&self) -> Kept {
        let mut kept = Kept::new(
            self.id,
            Arc::clone(&self.bitmap),
            self.saved.clone(),
            self.corner_card,
        );
        kept.parts = self.parts.clone();
        kept.warning_area = self.warning_area;
        if let Some(png) = &self.clip_png {
            kept = kept.with_clip_png(png.clone());
        }
        kept
    }

    /// The preview gives a failed save priority over copy and capture warnings.
    fn note(&self) -> PreviewNote {
        let saved_as = !self.auto_save && self.saved.is_some();
        if let Some((kind, reason)) = &self.save_failed {
            PreviewNote::SaveFailed {
                reason: reason.clone(),
                kind: *kind,
            }
        } else if self.copy == CopyEnd::Failed && saved_as {
            PreviewNote::SavedAfterCopyFailure
        } else if self.copy == CopyEnd::Failed {
            PreviewNote::CopyFailed
        } else if let Some(hidden) = &self.hidden {
            hidden.clone()
        } else if self.black {
            PreviewNote::MaybeProtected
        } else if self.copy == CopyEnd::Newer && saved_as {
            PreviewNote::SavedAfterNewerCopy
        } else if self.copy == CopyEnd::Newer {
            PreviewNote::NewerCopy
        } else if saved_as {
            PreviewNote::SavedAs
        } else {
            PreviewNote::None
        }
    }
}

/// What the toast says when a pin's picture can't be dragged to another app.
const DRAG_FAILED: &str = "Couldn\u{2019}t drag that image";

/// The toast when text (a colour's value, extracted text) can't go on the clipboard: the
/// clip window's words.
fn copy_failed_toast() -> ToastSays {
    ToastSays::Say(
        snip_render::ToastKind::Problem,
        crate::record_flow::COPY_FAILED_TITLE,
    )
}

/// Whether `o` hides what lies under it: a blur, a redaction, a filled shape, a solid line.
fn hides_part(o: &snip_draw::Object) -> bool {
    match o {
        snip_draw::Object::Blur(_) | snip_draw::Object::Redaction(_) => true,
        snip_draw::Object::Shape(s) if s.fill.is_some() => true,
        _ => snip_draw::solid_line(o),
    }
}

/// What a capture with a drawing delivers, once the drawing was painted in or not.
#[derive(Debug)]
enum DrawingOutcome {
    /// This picture goes to the clipboard and the file.
    Deliver(Bitmap),
    /// Nothing goes out: the drawing could not be painted into `plain`.
    Withhold { plain: Bitmap, error: WinError },
}

/// The rule for a drawing `flattened` into the picture or not: a picture never goes out
/// without its drawing. It may show what the user covered, and would count as the copy they
/// asked for.
fn drawing_outcome(flattened: Result<Bitmap, WinError>, plain: Bitmap) -> DrawingOutcome {
    match flattened {
        Ok(flat) => DrawingOutcome::Deliver(flat),
        Err(error) => DrawingOutcome::Withhold { plain, error },
    }
}

fn frozen_images(
    renderer: &Renderer,
    frozen: &Frozen,
    bounds: Rect,
    stop_on_error: bool,
) -> Result<Vec<(snip_render::Image, Point)>, WinError> {
    let mut images = Vec::new();
    let mut failed = None;
    for m in frozen.layout().monitors() {
        if let (Some(_), Some(texture)) = (m.bounds.intersect(&bounds), frozen.texture(m.id)) {
            match renderer.texture_image(texture) {
                Ok(image) => images.push((
                    image,
                    Point {
                        x: m.bounds.left,
                        y: m.bounds.top,
                    },
                )),
                Err(e) if stop_on_error => return Err(e),
                Err(e) => failed = Some(e),
            }
        }
    }
    failed.map_or(Ok(images), Err)
}

/// Quick markup's drawing `doc` painted into `region` of `frozen` on the graphics card,
/// straight from the frozen monitors' textures, starting an asynchronous read-back so the UI
/// thread never stalls the overlay's exit fade waiting for the GPU copy.
fn start_flatten_frozen(
    r: &Renderer,
    frozen: &Frozen,
    doc: &Document,
    region: &Region,
) -> Result<Flattening, WinError> {
    let images = frozen_images(r, frozen, region.bounds(), true)?;
    let parts: Vec<_> = images.iter().map(|(image, at)| (image, *at)).collect();
    start_flatten_parts(r, &parts, doc, region, None)
}

#[cfg(test)]
fn flatten_frozen(
    r: &Renderer,
    frozen: &Frozen,
    doc: &Document,
    region: &Region,
) -> Result<Picture, WinError> {
    let mut work = start_flatten_frozen(r, frozen, doc, region)?;
    let bitmap = work
        .wait()?
        .unwrap_or_else(|| Bitmap::new(region.bounds().size()));
    let all_black = snip_capture::is_all_black(&bitmap);
    Ok(Picture { bitmap, all_black })
}

/// `plain` (whose top-left pixel is `origin` in the drawing's coordinates) with what the
/// drawing hides covered in solid grey, on the processor: the corner card's picture of a
/// capture that was withheld.
fn masked(mut plain: Bitmap, doc: &Document, origin: Point) -> Bitmap {
    const GREY: [u8; 4] = [0x80, 0x80, 0x80, 0xff];
    let (w, h) = (plain.size.w as i64, plain.size.h as i64);
    for (_, o) in doc.objects() {
        if !hides_part(o) {
            continue;
        }
        let r = snip_draw::bounds(o);
        let span = |from: f32, to: f32, at: i32, most: i64| {
            let a = ((f64::from(from) - f64::from(at)).floor() as i64).clamp(0, most);
            let b = ((f64::from(to) - f64::from(at)).ceil() as i64).clamp(0, most);
            (a as usize, b as usize)
        };
        let (x0, x1) = span(r.left, r.right, origin.x, w);
        let (y0, y1) = span(r.top, r.bottom, origin.y, h);
        let row = w as usize * 4;
        for y in y0..y1 {
            if let Some(line) = plain.bgra.get_mut(y * row + x0 * 4..y * row + x1 * 4) {
                for px in line.as_chunks_mut::<4>().0 {
                    *px = GREY;
                }
            }
        }
    }
    plain
}

/// WM_QUERYENDSESSION's flag for an end Windows forces (`ENDSESSION_CRITICAL`): nothing can
/// stop it.
const ENDSESSION_CRITICAL: isize = 0x4000_0000;

/// Core's answer when Windows asks whether the session may end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndAnswer {
    /// It may end.
    Allow,
    /// Not now: editors have unsaved edits. Each is asked; `set_reason` when the block's
    /// reason (`ShutdownBlockReasonCreate`) is not set yet.
    Block { set_reason: bool },
}

/// The hidden window's session block and any consent to retry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct EndBlock {
    reason_set: bool,
    /// The question follows a veto. Allow one prompt retry for those
    /// same pictures, without giving up their recovery copies.
    retry_until: Option<Instant>,
    /// Stamp of the unsaved work covered by `retry_until`.
    retry_stamp: u64,
}

impl EndBlock {
    fn allow_retry(&mut self, now: Instant, stamp: u64) {
        self.retry_until = Some(now + Duration::from_secs(30));
        self.retry_stamp = stamp;
    }

    fn cancel_retry() {
        let mut block = END_BLOCK.get();
        block.retry_until = None;
        END_BLOCK.set(block);
    }

    // A modal loop can admit another query before serve_editors counts
    // a fast editor save's queued reply or a newly failed picture.
    fn protect_until_refresh() {
        Self::cancel_retry();
        UNSAVED_EDITORS.set(UNSAVED_EDITORS.get().max(1));
    }

    /// Read in handoff order. A worker acquires the reply count before
    /// releasing its write. A queued answer must be processed even if the
    /// user previously agreed to end the session with a stalled write.
    fn query(&mut self, unsaved: usize, lparam: isize) -> EndAnswer {
        if lparam & ENDSESSION_CRITICAL != 0 {
            return EndAnswer::Allow;
        }
        let allowed = self
            .retry_until
            .take()
            .is_some_and(|until| Instant::now() < until);
        let writing = SAVES.with(|s| s.busy());
        if (allowed || unsaved == 0 && !writing) && !SAVE_REPLIES.with(|s| s.busy()) {
            return EndAnswer::Allow;
        }
        let set_reason = !self.reason_set;
        self.reason_set = true;
        EndAnswer::Block { set_reason }
    }

    /// Whether to withdraw the reason after processing the latest replies.
    fn settle(&mut self, unsaved: usize) -> bool {
        let destroy = self.reason_set
            && (self.retry_until.is_some()
                || unsaved == 0 && !SAVES.with(|s| s.busy()) && !SAVE_REPLIES.with(|s| s.busy()));
        if destroy {
            self.reason_set = false;
        }
        destroy
    }
}

/// A round of unsaved-changes questions ([`App::advance_unsaved`]).
struct UnsavedRound {
    /// Core quits at its end (`snip quit`, Quit in the tray menu); else the session ends.
    quit: bool,
    /// The editors asked so far (their windows).
    asked: Vec<isize>,
    /// The first veto starts one bounded grace period, even across repeated queries.
    save_deadline: Option<Instant>,
}

/// Process-local correlation token for capture and delivery counters.
pub(crate) fn run_token() -> u64 {
    static RUN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *RUN.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64
    })
}

fn menu_capture(command: TrayCommand, can_record: bool) -> bool {
    matches!(command, TrayCommand::New | TrayCommand::TextExtractor)
        || (command == TrayCommand::Record && can_record)
}

/// How a capture starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    /// The overlay opens, in this mode or else the remembered one.
    Overlay(Option<ModeName>),
    /// PrtScn or Alt+PrtScn, with no overlay.
    Instant(InstantRequest),
    /// The Text extractor's overlay: a rectangle whose text is recognised,
    /// [`Trigger::TextExtractor`]. Never an instant capture: the picture is not delivered.
    TextExtractor,
    /// The overlay opened straight in the colour picker, [`Trigger::ColorPicker`]. Never an
    /// instant capture: the picture is not delivered.
    ColorPicker,
    /// The overlay opens on its Record side, in this mode or else the
    /// remembered one; never an instant capture.
    Record(Option<Mode>),
}

/// How an overlay opens with `check` read:
/// - Over a full-screen program whose pointer is free (a game menu showing the normal
///   pointer, a browser in F11): without taking focus, so the program is not minimised.
/// - Over a full-screen game that locks the pointer (hidden or clipped into a tight box,
///   e.g. War Thunder or Roblox first-person): focused, so Windows restores Facet's crosshair
///   cursor and releases the game's cursor lock on the already-frozen frame.
/// - Otherwise: the usual focused overlay.
fn overlay_activation(check: &FullScreenCheck) -> Activation {
    if check.is_full_screen_app() && !check.pointer_locked() {
        Activation::Unfocused
    } else {
        Activation::Focused
    }
}

/// The window the overlay keeps zones off for its session ([`Overlay::set_zone_game`]): the
/// exact foreground window `check` read, when the overlay opens without the focus
/// (`activation`) over a full-screen game. A browser in F11 or another full-screen app that
/// is no game keeps its zones.
fn zone_game_window(check: Option<&FullScreenCheck>, activation: Activation) -> Option<u64> {
    check
        .filter(|c| activation == Activation::Unfocused && c.is_full_screen_game())
        .and_then(|c| c.foreground)
}

/// Interactivity and the full-screen verdict at the start of the shortcut.
/// Warming the device and raising the overlay can take longer than this check lasts.
struct PrefixCheck {
    started: Instant,
    foreground: isize,
    screen: FullScreenCheck,
}

impl PrefixCheck {
    fn reuse(self, now: Instant, current: impl FnOnce() -> isize) -> Option<FullScreenCheck> {
        // The foreground may have changed during the shell query and changed
        // back while preparing the overlay. Check the actual verdict too.
        (self.screen.verified_foreground() == Some(self.foreground)
            && now.saturating_duration_since(self.started) <= Duration::from_millis(100)
            && current() == self.foreground)
            .then_some(self.screen)
    }
}

/// A display's return is a chance to leave a working software fallback.
/// Windows also reports the current state at registration. Only an off
/// followed by on earns a retry, and a second off cancels a pending one.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum DeviceRetry {
    #[default]
    None,
    DisplayOff,
    Pending,
}

impl DeviceRetry {
    fn display_on(&mut self, software: bool) -> bool {
        if *self != Self::DisplayOff {
            return false;
        }
        *self = if software { Self::Pending } else { Self::None };
        software
    }

    /// Even a prefix without duplication sessions holds the GPU priority
    /// of the current device. Keep it until the boost is returned or used.
    fn waits_for_prefix<T>(self, prefix: &Warm<T>) -> bool {
        self == Self::Pending && prefix.deadline().is_some()
    }

    fn take_if_idle(&mut self, busy: bool) -> bool {
        if busy || *self != Self::Pending {
            return false;
        }
        *self = Self::None;
        true
    }
}

/// Trimming has to wait for prepared capture textures too. The prefix's own
/// paint cooldown still depends only on drawing.
fn graphics_in_use<T>(drawing: bool, prefix: &Warm<Option<T>>) -> bool {
    drawing || prefix.has_sessions()
}

/// Prepare the same bar we will show. The last session may have reported no choices
/// (for example a colour pick), or Settings may have changed since that session.
fn capture_choices(
    start: Start,
    remembered: Option<(Mode, bool)>,
    saved: &Screenshots,
) -> (Mode, bool) {
    let (mode, quick_markup) =
        remembered.unwrap_or((mode_from_name(saved.mode), saved.quick_markup));
    let mode = match start {
        Start::Overlay(Some(named)) => mode_from_name(named),
        Start::Record(Some(named)) => named,
        _ => mode,
    };
    (mode, quick_markup)
}

/// Whether freezing the screen may schedule a deferred live-screen WGC capture to scrub a
/// software pointer: disabled over full-screen games so Desktop Duplication's immediate
/// frame is kept final (never overwritten after focus changes, never toggling
/// `WDA_EXCLUDEFROMCAPTURE`, and never stalling `settle()`).
fn should_defer_clean(check: Option<&FullScreenCheck>) -> bool {
    !check.is_some_and(FullScreenCheck::is_full_screen_app)
}

/// Whether the capture `start` opens asks the zones' worker for the top-level windows at
/// the key press ([`Overlay::zone_windows_ahead`]): the overlay opens (Snip or Record side)
/// in a mode that brings no window list of its own. `remembered` is the
/// mode of the last capture of this run, `saved` the settings' one. Window mode lists
/// the windows itself before it shows; the tools opened by their own key show no zones.
fn lists_windows_ahead(
    start: Start,
    remembered: Option<Mode>,
    saved: Mode,
    zones: RectangleZones,
) -> bool {
    let mode = match start {
        Start::Overlay(mode) => mode.map(mode_from_name),
        Start::Record(mode) => mode,
        _ => return false,
    };
    zones != RectangleZones::Off && mode.or(remembered).unwrap_or(saved) != Mode::Window
}

/// Whether the overlay opened over a full-screen game (and its monitor rect if known),
/// independent of `[recording] game_mode`, so foreground helper safety and per-output VRR
/// pacing never depend on a recording preference.
fn overlay_full_screen_game(check: Option<&FullScreenCheck>) -> Option<Option<Rect>> {
    check.filter(|c| c.is_full_screen_game()).map(|c| c.monitor)
}

/// Whether recordings started from the overlay over a full-screen game should use quiet
/// game mode (`RecordJob::quiet_game = true`), gated by `[recording] game_mode`.
fn overlay_quiet_game_recording(
    check: Option<&FullScreenCheck>,
    game_mode: bool,
) -> Option<Option<Rect>> {
    if game_mode {
        overlay_full_screen_game(check)
    } else {
        None
    }
}

/// The verified game HWND and its monitor to start recording immediately (skipping the
/// freeze, overlay and countdown) when `Start::Record(_)` fires while a full-screen game is
/// in front and `[recording] game_mode` is on. The verdict and verified HWND travel together
/// so the commit site can positively verify the game still owns foreground at commit time.
fn instant_game_record_target(
    start: Start,
    check: Option<&FullScreenCheck>,
    recording_active: bool,
    recording_offered: bool,
    game_mode: bool,
) -> Option<(isize, Rect)> {
    if !matches!(start, Start::Record(_)) || recording_active || !recording_offered || !game_mode {
        return None;
    }
    let check = check?;
    let game_hwnd = check.verified_full_screen_game()?;
    let monitor = check.monitor?;
    Some((game_hwnd, monitor))
}

/// The mode an `ms-screenclip:` link that names a mode or a delay opens the overlay in: the
/// one it names, else the remembered one, else the saved one, but never Full screen, which
/// takes the picture with no selection. Windows' own keys send neither, so only links that
/// any page or program can open come here, and they always wait for the user, as Snipping
/// Tool's do.
fn link_mode(named: Option<ModeName>, remembered: Option<ModeName>, saved: ModeName) -> ModeName {
    match named.or(remembered).unwrap_or(saved) {
        ModeName::FullScreen => ModeName::Rectangle,
        mode => mode,
    }
}

/// One request through both freeze attempts, even if the window moves.
/// None takes the whole screen. Some(0) queries the foreground window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InstantRequest {
    window: Option<isize>,
    ticket: snip_output::ClipTicket,
}

impl InstantRequest {
    fn new(window: Option<isize>, sequence: u32) -> Self {
        Self {
            window,
            ticket: snip_output::ClipTicket::at_sequence(sequence),
        }
    }

    fn kind(self) -> InstantKind {
        if self.window.is_some() {
            InstantKind::Window
        } else {
            InstantKind::FullScreen
        }
    }

    fn trigger(self) -> Trigger {
        if self.window.is_some() {
            Trigger::WindowNow
        } else {
            Trigger::FullScreenNow
        }
    }
}

/// Which kind of instant (no-overlay) capture is being delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstantKind {
    /// Plain PrtScn with `print_screen_full_screen` on.
    FullScreen,
    /// Alt+PrtScn with `take_window_key` on.
    Window,
}

/// Only a session that can deliver a screenshot needs a copy of the pointer.
/// Classic Record can switch to Snip, but instant recording cannot.
fn screenshot_pointer(start: Start, screenshots: &Screenshots) -> bool {
    screenshots.pointer
        && match start {
            Start::Overlay(_) | Start::Instant(_) => true,
            Start::Record(_) => !screenshots.unified_overlay,
            Start::TextExtractor | Start::ColorPicker => false,
        }
}

/// The region a capture of `start` takes at once, with no overlay; `None` when the overlay
/// opens (or when a window capture's frame lies wholly outside every monitor).
/// Plain PrtScn with `print_screen_full_screen` on takes the whole virtual screen of
/// `layout` (gaps between monitors come out transparent); Alt+PrtScn with `take_window_key`
/// on takes `window_frame` cut to the monitors of `layout`.
fn instant_region(start: Start, layout: &Layout, window_frame: Option<Rect>) -> Option<Rect> {
    let Start::Instant(request) = start else {
        return None;
    };
    match request.window {
        None => Some(layout.virtual_bounds()),
        Some(_) => {
            window_frame.and_then(|frame| crate::window_copy::clip_window_to_screens(frame, layout))
        }
    }
}

/// Finish only the pixels needed for this screenshot before logging its capture method.
fn settle_instant(frozen: &mut Frozen, region: Rect) {
    let waited = Instant::now();
    if !frozen.settle_for_output(region).is_empty() {
        info!(
            clean_wait_ms = ms_since(waited),
            "capture: waited for the pointer-free picture"
        );
    }
}

/// Samples the active window around a freeze, including any deferred pointer-free frame.
fn freeze_window<T>(
    hwnd: isize,
    mut frame: impl FnMut(isize) -> Option<Rect>,
    mut freeze: impl FnMut(Rect) -> Result<T, CaptureError>,
) -> Result<Option<T>, CaptureError> {
    let Some(mut before) = frame(hwnd) else {
        return Ok(None);
    };
    // A move or DPI change can put unrelated pixels under the old frame. Try once
    // more with a fresh picture of the same window. Never follow it indefinitely.
    for _ in 0..2 {
        let pixels = freeze(before)?;
        let Some(after) = frame(hwnd) else {
            return Ok(None);
        };
        if after == before {
            return Ok(Some(pixels));
        }
        before = after;
    }
    Ok(None)
}

/// A window that waits to show after a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    Toast,
    Card,
    NotifyFailure(u64),
    Failure(u64),
    SaveWarning(u64, Rect),
    SettingsNotSaved,
}

/// Where the last confirmed capture is on its way to the clipboard. The UI thread never
/// waits for it: later turns of the loop look whether the graphics card has copied the
/// picture back ([`App::poll_reading`]), and the clipboard's thread answers through the
/// mailbox ([`Event::Copied`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Stage {
    /// No capture under way.
    #[default]
    Idle,
    /// The picture of this capture is being read back from the graphics card.
    Reading(u64),
    /// The clipboard's thread has it and has not answered.
    Copying(u64),
    /// The clipboard answered: `true` when the picture is on it.
    Answered(u64, bool),
}

impl Stage {
    /// The picture of capture `id` is read back and handed to the clipboard.
    fn read(self, id: u64) -> Stage {
        match self {
            Stage::Reading(r) if r == id => Stage::Copying(id),
            other => other,
        }
    }

    /// The read back failed. When the clipboard already had the capture's block
    /// (`handed`), the copy stands and its answer is still waited for (or came); otherwise
    /// the capture is over.
    fn read_failed(self, handed: bool) -> Stage {
        match self {
            Stage::Copying(_) | Stage::Answered(..) if handed => self,
            _ => Stage::Idle,
        }
    }

    /// The clipboard's answer for capture `id`; `None` when this is not the copy waited for
    /// (an earlier capture's, answering after a new capture was confirmed).
    fn answer(self, id: u64, copied: bool) -> Option<Stage> {
        match self {
            Stage::Copying(c) if c == id => Some(Stage::Answered(id, copied)),
            _ => None,
        }
    }

    /// The toast and the card wait: whether they show, and what the card says, depend on
    /// the copy's answer.
    fn holds_windows(self) -> bool {
        matches!(self, Stage::Reading(_) | Stage::Copying(_))
    }
}

/// What shows on this turn of the loop: nothing while the copy has not answered (`held`,
/// [`Stage::holds_windows`]), nor while the overlay needs the UI thread (`overlay_busy`):
/// open (a new capture's, or with Quick markup's strip, where they would sit over it), or
/// closing with its exit's frame not yet presented on every monitor. Its exit fade does not
/// hold them: the compositor runs it with no frames of ours, and they show over it the
/// moment the clipboard has the picture. Else the toast first, then the corner card on a
/// later turn, so each turn does little (a Windows notification, only handed to its thread,
/// goes in the toast's turn: [`App::show_waiting`]).
fn next_show(toast: bool, card: bool, held: bool, overlay_busy: bool) -> Option<Show> {
    if overlay_busy || held {
        None
    } else if toast {
        Some(Show::Toast)
    } else if card {
        Some(Show::Card)
    } else {
        None
    }
}

/// A name for this run of Core, different from every earlier run's: the process id and the
/// start time. Hex digits and a dash, so it never holds the click arguments' `:`.
fn session_name() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{:x}-{:x}",
        std::process::id(),
        nanos & u128::from(u64::MAX)
    )
}

/// The milliseconds since `t`.
pub(crate) fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Where the time went after a capture was confirmed, logged once its toast and card have
/// shown (`capture: after confirm`). `*_at_ms` count from the confirmation. `read_ms` runs
/// to the picture being back from the graphics card, `copy_ms` from there to the clipboard's
/// thread having placed it; either is missing if that never happened. `over_fade`: the
/// toast or the card showed while the overlay's exit fade still ran.
struct Delivery {
    capture: u64,
    confirmed: Instant,
    read_ms: Option<f64>,
    copy_ms: Option<f64>,
    /// When the toast started to show, and how long showing it took.
    toast: Option<(f64, f64)>,
    /// The toast's show in steps, and whether it was staged while the copy ran
    /// ([`App::stage_toast`]): then only `show_ms` came after the clipboard's answer.
    toast_steps: Option<(ShowSteps, bool)>,
    card: Option<(f64, f64)>,
    over_fade: bool,
}

impl Delivery {
    fn log(&self) {
        info!(
            read_ms = self.read_ms,
            copy_ms = self.copy_ms,
            toast_at_ms = self.toast.map(|t| t.0),
            toast_ms = self.toast.map(|t| t.1),
            toast_place_ms = self.toast_steps.map(|s| s.0.place_ms),
            toast_paint_ms = self.toast_steps.map(|s| s.0.paint_ms),
            toast_show_ms = self.toast_steps.map(|s| s.0.show_ms),
            toast_staged = self.toast_steps.map(|s| s.1),
            card_at_ms = self.card.map(|c| c.0),
            card_ms = self.card.map(|c| c.1),
            over_fade = self.over_fade,
            "capture: after confirm"
        );
    }
}

/// A failed capture can need a toast instead of a card.
#[derive(PartialEq, Eq)]
enum Warning {
    Ready,
    Showing,
    Deferred,
}

/// What still has to show after the copy has answered ([`next_show`]).
#[derive(Default)]
struct Waiting {
    /// Displaced writes awaiting a result. Failed writes move to recovery.
    earlier: Vec<LastCapture>,
    recovery: recovery::Recoveries,
    /// Attempt that produced the picture, distinct from its delivery id.
    picture_attempt: Option<u64>,
    /// The toast, for a capture with these bounds, and what it says. Set when the picture
    /// is read back, dropped if the copy's answer says no toast ([`toast_wanted`]).
    toast: Option<(Rect, ToastSays)>,
    /// The corner card, as [`App::show_card`] decides.
    card: bool,
    timing: Option<Delivery>,
    /// The toast of capture `.0`, made ready while its copy runs ([`App::stage_toast`]).
    staged: Option<(u64, StagedToast)>,
}

impl Waiting {
    fn interrupt_warning(&mut self) {
        if let Some(f) = self.recovery.showing_warning() {
            f.warning = Some(Warning::Ready);
        }
    }

    fn retry_delivery(&mut self) {
        for f in &mut self.recovery.pending {
            if f.offer == Offer::Deferred && f.source.corner_card {
                f.offer = Offer::Waiting;
                if f.warning != Some(Warning::Showing) {
                    f.warning = None;
                }
            } else if f.warning == Some(Warning::Deferred) {
                f.warning = Some(Warning::Ready);
            }
        }
    }

    fn finish_warning(&mut self, failed: bool) {
        if let Some(f) = self.recovery.showing_warning() {
            f.warning = failed.then_some(Warning::Deferred);
            if !failed {
                f.source.warning_area = None;
            }
        }
    }

    /// Accept a picture's answer even when a newer picker or extractor
    /// has already started its own fade.
    fn answer_picture(
        &self,
        stage: &mut Stage,
        capture: u64,
        copied: bool,
        fading: Option<u64>,
        hand_back: impl FnOnce(),
    ) -> bool {
        let Some(answer) = stage.answer(capture, copied) else {
            return false;
        };
        *stage = answer;
        // A colour or text confirmation can own the fade without replacing
        // the picture that is waiting for its answer.
        if self.picture_attempt.is_some() && self.picture_attempt == fading {
            hand_back();
        }
        true
    }
}

/// A copy that closes the picker or extractor. A newer capture may already
/// have started by the time the clipboard answers.
#[derive(Clone, Copy)]
struct TextNotice {
    capture: u64,
    at: Rect,
    success: Option<ToastSays>,
}

impl TextNotice {
    /// Only the current capture can put up a toast and return the foreground.
    fn finish(self, current: u64, copied: bool, waiting: &mut Waiting) -> bool {
        if self.capture != current {
            return false;
        }
        let says = if copied {
            self.success
        } else {
            Some(copy_failed_toast())
        };
        if let Some(says) = says {
            waiting.toast = Some((self.at, says));
        }
        true
    }
}

/// What came while the session was locked and shows at the unlock: the newest of each kind,
/// so nothing piles up. A capture's own toast and card wait in [`Waiting`].
#[derive(Default)]
struct Held {
    toast: Option<(Rect, ToastSays)>,
    /// Told once per file version. A later toast must not displace it before unlock.
    settings_not_saved: bool,
    /// A recording's notice, as [`App::show_clip_notice`] takes it.
    clip: Option<(u64, ClipNotice, bool)>,
}

/// What a capture says that was finished because something other than the user closed its
/// overlay (a monitor came or went, the session locked).
const CLOSED_COPIED: &str = "Capture closed and copied to clipboard";
const CLOSED_COPIED_SAVED: &str = "Capture closed, copied and saved";
const CLOSED_SAVED: &str = "Capture closed and saved";
const CLOSED_NOT_COPIED: &str = "Capture closed, but it couldn\u{2019}t be copied";

/// Such a capture, until its toast says what became of it: once its copy has answered and
/// no save of it runs. Also one whose picture could not be read back after the clipboard
/// was given its block: no picture comes to say it.
struct ClosedCapture {
    id: u64,
    area: Rect,
    /// Its picture could not be read back: nothing is saved, and with `Some(true)` something
    /// should have been.
    unread: Option<bool>,
    copy: Option<CopyEnd>,
    saving: bool,
    saved: bool,
}

impl ClosedCapture {
    fn new(id: u64, area: Rect) -> ClosedCapture {
        ClosedCapture {
            id,
            area,
            unread: None,
            copy: None,
            saving: false,
            saved: false,
        }
    }
}

/// What a capture whose picture could not be read back says, once its copy ended as `copy`:
/// nothing for a newer copy. `to_save` when it was to be saved too.
fn unread_says(copy: CopyEnd, to_save: bool) -> Option<ToastSays> {
    match copy {
        CopyEnd::Failed => Some(copy_failed_toast()),
        _ if to_save => Some(ToastSays::Say(
            snip_render::ToastKind::Problem,
            crate::editor_window::SAVE_FAILED,
        )),
        CopyEnd::Copied => Some(ToastSays::Copied),
        CopyEnd::Newer => None,
    }
}

/// The toast of such a capture, once its copy has answered. With a newer copy on the
/// clipboard it says only that it was saved, if it was.
fn closed_says(copy: CopyEnd, saved: bool) -> Option<ToastSays> {
    use snip_render::ToastKind;
    let (kind, text) = match (copy, saved) {
        (CopyEnd::Failed, _) => (ToastKind::Problem, CLOSED_NOT_COPIED),
        (CopyEnd::Copied, true) => (ToastKind::Done, CLOSED_COPIED_SAVED),
        (CopyEnd::Copied, false) => (ToastKind::Done, CLOSED_COPIED),
        (CopyEnd::Newer, true) => (ToastKind::Done, CLOSED_SAVED),
        (CopyEnd::Newer, false) => return None,
    };
    Some(ToastSays::Say(kind, text))
}

/// Whether the "copied" toast shows: only when the picture is on the clipboard, and
/// `copied_toast` is on.
fn toast_wanted(copy: CopyEnd, screenshots: &Screenshots) -> bool {
    copy == CopyEnd::Copied && screenshots.copied_toast
}

/// Whether the sound plays, as soon as the clipboard's thread answers: only when the picture
/// is on the clipboard, and `sound` is on.
fn sound_wanted(copy: CopyEnd, screenshots: &Screenshots) -> bool {
    copy == CopyEnd::Copied && screenshots.sound
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureOutput {
    Image,
    PngFile,
    SaveAs,
}

fn capture_toast(instant: Option<InstantKind>, output: CaptureOutput, saving: bool) -> ToastSays {
    match instant {
        _ if output == CaptureOutput::PngFile => ToastSays::Say(
            snip_render::ToastKind::Done,
            snip_render::TOAST_TEXT_PNG_FILE,
        ),
        Some(InstantKind::Window) if saving => ToastSays::WindowCopiedAndSaved,
        Some(InstantKind::Window) => ToastSays::WindowCopied,
        Some(InstantKind::FullScreen) | None => ToastSays::screenshot(saving),
    }
}

/// A confirmed capture whose picture is still on its way back from the graphics card.
struct Reading {
    parts: crate::overlay_window::Retained,
    id: u64,
    coming: Coming,
    /// The selection's bounds, where the toast shows.
    bounds: Rect,
    /// Quick markup's drawing (virtual-desktop pixels) and the region it is cut to: painted
    /// into the picture once it is back.
    drawing: Option<(Document, Region)>,
    output: CaptureOutput,
    corner_card: bool,
    /// True when the overlay's background monitor scan already confirmed zero capture-hiding
    /// display-affinity windows over the desktop, so `on_read` can skip a redundant UI scan.
    skip_hidden_scan: bool,
    started: Instant,
    /// The capture was pinned: its picture is saved as auto-save says and kept as the
    /// pin's PNG, never copied, with no sound, toast or card.
    pin: Option<PinId>,
    /// An instant capture with no overlay (PrtScn full-screen or Alt+PrtScn active window).
    instant: Option<InstantKind>,
    /// When its copy was asked for: anything copied since stays.
    ticket: snip_output::ClipTicket,
    /// The clipboard's block, written straight from the read back ([`ClipTap`]), which the
    /// clipboard gets before the picture is in.
    clip: Option<ClipFeed>,
}

/// A capture's way to the clipboard ahead of its picture: the copy writes the clipboard's
/// CF_DIBV5 straight from the mapped read back ([`ClipTap`]), then copies the picture. The
/// block goes to the clipboard on the first turn it is in ([`App::feed_clipboard`]); the
/// picture follows for the PNG, the save, the card and the notification.
struct ClipFeed {
    /// Where the copy leaves the written block.
    slot: Arc<Mutex<Option<snip_output::DibBlock>>>,
    /// Once the block is handed to the clipboard: where the picture goes for its PNG, and
    /// the clipboard's PNG.
    handed: Option<(Rc<DuePicture>, snip_output::ClipPng)>,
    /// The clipboard's answer, when it came before the picture, and when.
    answer: Option<(CopyEnd, Instant)>,
}

/// Where a picture goes for the PNG of a block already on the clipboard. The session's end
/// lets go of it ([`drop_due_picture`]): the clipboard then renders without waiting for a
/// picture this thread can no longer send.
type DuePicture = RefCell<Option<snip_output::PictureSender>>;

/// Lets go of the picture the clipboard's PNG waits for, if any, so rendering the clipboard
/// at the session's end does not wait for this (blocked) thread.
fn drop_due_picture() {
    let Some(due) = DUE_PICTURE.with(|cell| cell.take().upgrade()) else {
        return;
    };
    let sender = due.try_borrow_mut().ok().and_then(|mut s| s.take());
    if sender.is_some() {
        info!("session end: the clipboard's PNG goes without the picture still on its way");
    }
}

/// Writes a capture's CF_DIBV5 from the mapped read back, on the thread that copies it, and
/// leaves it in its [`ClipFeed`]'s slot.
struct ClipTap {
    block: Option<snip_output::DibBlock>,
    slot: Arc<Mutex<Option<snip_output::DibBlock>>>,
    /// Wakes the UI thread to hand the block over.
    wake: snip_win::Wake,
}

impl snip_capture::Tap for ClipTap {
    fn rows(&mut self, size: snip_geometry::Size) -> Option<&mut [u8]> {
        match snip_output::DibBlock::new(size) {
            Ok(block) => self.block = Some(block),
            // The picture then goes to the clipboard as it did before.
            Err(e) => warn!("capture: no block for the clipboard: {e}"),
        }
        self.block.as_mut().map(snip_output::DibBlock::pixels_mut)
    }

    fn done(self: Box<Self>, written: bool) {
        if written && let Some(block) = self.block {
            *self.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(block);
            (self.wake)();
        }
    }
}

impl Reading {
    /// The copy thread is copying its picture and wakes the UI thread when done.
    fn copying(&self) -> bool {
        matches!(&self.coming, Coming::Read(rb) if rb.copying())
    }
}

/// How the picture of a [`Reading`] comes.
enum Coming {
    /// Copied back from the graphics card, taken once it is there.
    Read(Readback),
    /// Flattened on the graphics card ([`start_flatten_frozen`]), read back asynchronously
    /// so annotated confirms never block the overlay's exit fade.
    Flattened {
        work: Flattening,
        objects: usize,
        started: Instant,
    },
}

/// The wait between two looks at a readback when nothing animates to turn the loop. The
/// standard library's sleep uses a high-resolution timer, so this is not rounded up to the
/// 15.6 ms system tick.
const READ_POLL: Duration = Duration::from_millis(1);
/// How long after a confirmed capture's GPU copy starts `App::run` yields instead of sleeping
/// [`READ_POLL`]: discrete GPUs finish a selection `CopySubresourceRegion` in ~0.1–0.3 ms,
/// whereas `sleep(1 ms)` adds 1–2 ms to `confirm_to_clipboard_ms`.
const FAST_READ_POLL_WINDOW: Duration = Duration::from_millis(2);
/// Past this, a readback is waited for: the graphics card is stuck or gone, and Map then
/// returns at once or reports the lost device.
const READ_LIMIT: Duration = Duration::from_secs(1);

/// A large pin can finish after the editor that requested it has closed.
#[derive(Clone)]
struct PinEditor {
    name: Option<Arc<str>>,
    hwnd: isize,
    opened_picture: bool,
}

/// What a flattening of an editor's picture for a pin is for ([`App::poll_pin_flattens`]).
enum PinFlat {
    /// The pin's PNG, for its menu.
    Png(PinId),
    /// A picture too large for a pin's layer, scaled down and then pinned centred on
    /// `centre` ([`App::pin_large_from_editor`]); `editor` says so if still open.
    Large { editor: PinEditor, centre: Point },
}

/// A flattening for a pin on its way back from the graphics card ([`App::pin_flattens`]).
struct PinWork {
    what: PinFlat,
    work: Flattening,
    /// For a large pin read back in one strip, the crop to fill around it.
    strip: Option<PinStrip>,
    /// The bands back at the last look ([`Flattening::arrived`]).
    arrived: usize,
    /// When the card last gave something back: a band, or at first the start.
    since: Instant,
}

impl PinWork {
    fn new(what: PinFlat, work: Flattening) -> PinWork {
        PinWork {
            what,
            work,
            strip: None,
            arrived: 0,
            since: Instant::now(),
        }
    }

    /// Whether the card has given nothing back for [`READ_LIMIT`] at `now`. A picture made in
    /// bands may take longer than that in all: each band that comes starts the time again.
    fn stuck(&mut self, now: Instant) -> bool {
        let arrived = self.work.arrived();
        if arrived != self.arrived {
            self.arrived = arrived;
            self.since = now;
        }
        now.saturating_duration_since(self.since) >= READ_LIMIT
    }

    /// The picture if it is back, without waiting, unless the card is stuck: then waiting,
    /// for a picture made in bands only for its next one.
    fn take(&mut self, now: Instant) -> Result<Option<Bitmap>, WinError> {
        if self.stuck(now) {
            self.work.wait_next()
        } else {
            self.work.poll()
        }
    }
}

struct PinStrip {
    original: Arc<Bitmap>,
    crop: Rect,
    area: Rect,
}

/// The picture [`App::fit_large_pin`] scales down.
enum LargePin {
    /// Flattened with its drawing.
    Flat(Bitmap),
    /// The editor's own copy, with no drawing: read, not taken.
    Original(Arc<Bitmap>),
    /// A crop alone, or with one band of changed rows.
    Crop {
        original: Arc<Bitmap>,
        bounds: Rect,
        rows: Option<(Rect, Bitmap)>,
    },
}

/// High-frequency pointer messages whose per-packet `App::drain()` is deferred to the end of
/// the `PeekMessageW` burst loop in [`App::animation_turn`] and [`App::pump`].
fn is_high_freq_pointer_msg(msg: u32) -> bool {
    matches!(msg, WM_INPUT | WM_MOUSEMOVE | WM_SETCURSOR)
}

/// How `App::run` paces between non-blocking GPU readback polls when nothing is animating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadPoll {
    Yield,
    Sleep(Duration),
    /// Wait for a message, at most this many milliseconds: the copy thread's wake ends it.
    Wait(u32),
}

/// How long the loop waits for the copy thread's wake at most: it always comes, so this only
/// bounds a turn of the loop (and lets [`READ_LIMIT`] be looked at).
const COPY_WAIT_MS: u32 = 20;

/// `copying`: the copy thread copies the picture and wakes the loop when done (and when the
/// clipboard's block is written), so past the first [`FAST_READ_POLL_WINDOW`] the loop sleeps
/// until then. Within it the loop yields, which notices a short copy a little sooner than a
/// wake does (measured); the graphics card's own copy has no event to wait on at all.
fn read_poll_mode(reading_elapsed: Option<Duration>, copying: bool) -> ReadPoll {
    if reading_elapsed.is_some_and(|e| e < FAST_READ_POLL_WINDOW) {
        ReadPoll::Yield
    } else if copying {
        ReadPoll::Wait(COPY_WAIT_MS)
    } else {
        ReadPoll::Sleep(READ_POLL)
    }
}

/// The note for another program's window over `area` that hides itself from captures (a
/// game in front, for one), if there is one: the capture is made and copied anyway, and
/// its notice says so ([`PreviewNote::HidesItself`]). Never worked around.
fn hidden_from_capture(area: Rect) -> Option<PreviewNote> {
    let started = Instant::now();
    let found = snip_win::hidden_window_over(area)?;
    let black = found.hides == snip_win::Hides::Black;
    warn!(
        pid = found.pid,
        black,
        ms = ms_since(started),
        "capture: a window over the area hides itself from captures"
    );
    let name = snip_render::hidden_window_name(&found.name, found.titled);
    Some(PreviewNote::hides_itself(&name, black))
}

/// What the toast says once Windows' Alt+PrtScn has copied the active window: that it was
/// copied; or, when that window hides itself from screenshots (`hidden`), so that what was
/// copied is what is behind it or black, that, as a problem.
fn window_copy_says(hidden: Option<&snip_win::HiddenWindow>) -> ToastSays {
    let Some(h) = hidden else {
        return ToastSays::WindowCopied;
    };
    let name = snip_render::hidden_window_name(&h.name, h.titled);
    let line = snip_render::hides_itself_line(&name, h.hides == snip_win::Hides::Black);
    ToastSays::Say(
        snip_render::ToastKind::Problem,
        snip_render::kept_line(line).unwrap_or(snip_render::HIDES_ITSELF_TEXT),
    )
}

/// Whether the corner preview (or the Windows notification) shows with this note:
/// `preview` decides for a capture or a recording that went well, `preview_errors` for one
/// with a problem to report. What is hidden is still logged where it happens.
fn preview_wanted(note: &PreviewNote, screenshots: &Screenshots) -> bool {
    match note {
        PreviewNote::None
        | PreviewNote::SavedAfterNewerCopy
        | PreviewNote::SavedAs
        | PreviewNote::NewerCopy
        | PreviewNote::ClipSaved { warning: None, .. } => screenshots.preview,
        PreviewNote::CopyFailed
        | PreviewNote::SavedAfterCopyFailure
        | PreviewNote::SaveFailed { .. }
        | PreviewNote::MaybeProtected
        | PreviewNote::HidesItself { .. }
        | PreviewNote::ClipSaved {
            warning: Some(_), ..
        }
        | PreviewNote::ClipMessage { .. } => screenshots.preview_errors,
    }
}

/// Core. Lives on the thread that made it, which runs its messages with [`App::run`] (or,
/// in tests, [`App::run_pending`]).
pub struct App {
    settings_path: PathBuf,
    /// Writes Core's remembered choices into the settings file off this thread
    /// ([`App::write_setting`]).
    settings_writer: snip_settings::Writer,
    /// Latest click per switch, initially the start of this Core session.
    microphone_at: i64,
    system_sound_at: i64,
    /// Incremented after each [`App::write_setting`] enqueue so off-thread reloads never
    /// overwrite a newer in-memory Core write with a stale snapshot from disk.
    settings_write_gen: Arc<AtomicU64>,
    /// The number of the next look at the settings file, for every reader of it.
    settings_looks: Arc<AtomicU64>,
    /// The newest look used ([`SettingsLook::order`]).
    settings_look: u64,
    /// True while a fallback off-thread reload (scheduled after dropping a stale snapshot) is
    /// already in flight, bounding fallback threads to at most one.
    settings_reload_pending: bool,
    settings: Settings,
    /// The mode and Quick markup state the overlay last closed with.
    remembered: Option<(Mode, bool)>,
    /// The tool last chosen, shared by the overlay and every editor.
    tools: ToolMemory,
    /// The tool [`TOOL_TIMER`] is set to write; `None` while no write waits.
    tool_due: Option<ToolName>,
    paused: bool,
    use_keys: bool,
    /// Tests that open an overlay on a real desktop ignore the session's own notices (a
    /// lock, the display going to sleep), which would close it halfway through.
    #[cfg(test)]
    ignore_system_closes: bool,
    /// First run is done: until it is, Core takes no key and changes no
    /// Windows setting. Decided at start from the file as it was; then it only turns on,
    /// when the first-run page's "Done" writes `first_run_done = true`.
    first_run_done: bool,
    /// Starts the windows helper's windows.
    ui: UiLauncher,
    freeze: FreezeFn,
    tray_factory: TrayFactory,
    /// The tray icon, while `general.tray_icon` is on and it could be made.
    tray: Option<Box<dyn TrayIcon>>,
    /// The tray icon's menu, while it is open or closing.
    tray_menu: Option<TrayMenuWindow>,
    /// The windows helper was warmed as the tray menu opened; told `cool` once it closes.
    ui_warmed: bool,
    /// A pin's right-click menu, while open: the pin, and the menu (the tray menu's window
    /// and design).
    pin_menu: Option<(PinId, TrayMenuWindow)>,
    /// The pin menu's window, kept hidden between uses.
    pin_menu_slot: HostSlot,
    /// Its window, hidden while it waits for the next opening.
    tray_menu_slot: HostSlot,
    system: Rc<RefCell<System>>,
    events: Receiver<Event>,
    mailbox: Mailbox,
    hwnd: HWND,
    /// The hidden window's registration for the session display's state (on, off, dimmed),
    /// unregistered before the window goes.
    display_notify: Option<HPOWERNOTIFY>,
    /// The lines of the toasts asked for, also when none could show (tests).
    #[cfg(test)]
    toasts_said: Vec<&'static str>,
    /// Windowless tests can accept a card and choose a file without opening either window.
    #[cfg(test)]
    test_cards: Option<Sender<(u64, PreviewNote)>>,
    #[cfg(test)]
    test_toast: Option<Sender<ToastSays>>,
    #[cfg(test)]
    test_save_elsewhere: Option<PathBuf>,
    keys: Keys,
    /// What the last [`App::apply`] did, with the failed keys kept up to date as keys are
    /// installed and dropped (pause).
    applied: Applied,
    /// Settings read while a capture was under way, applied when it ends.
    deferred: Option<Settings>,
    /// How many times a key was registered with Windows: each hotkey, and the keyboard hook
    /// once for all of its keys.
    key_registrations: u64,
    watcher: Option<SettingsWatcher>,
    overlay: Option<Overlay>,
    preview: Option<Preview>,
    /// The "copied" toast, until it has closed itself.
    toast: Option<Toast>,
    /// The toast's and the card's windows, hidden while they wait for their next use.
    toast_slot: HostSlot,
    card_slot: HostSlot,
    /// The toast and the card of the last capture, until they show.
    waiting: Waiting,
    /// After Alt+PrtScn: waiting for Windows' copy to reach the clipboard.
    window_copy: WindowCopyWatch,
    /// The active window Alt+PrtScn copies hides itself from screenshots: its toast says so
    /// ([`window_copy_says`]).
    window_copy_hidden: Option<snip_win::HiddenWindow>,
    /// The hidden window gets `WM_CLIPBOARDUPDATE` ([`App::sync_clipboard_listener`]).
    clipboard_listening: bool,
    /// Where the last confirmed capture is on its way to the clipboard.
    stage: Stage,
    /// Its picture, while the graphics card copies it back.
    reading: Option<Reading>,
    saver: Option<SaveWorker>,
    last: Option<LastCapture>,
    next_capture: u64,
    /// The next number of a recording's notice: a sequence of its own, so a clip never
    /// makes the last capture's notice older than the latest ([`CLIP_IDS`]).
    next_clip: u64,
    /// The newest one's that was told of.
    newest_clip: u64,
    captures_started: u64,
    last_ignored_trigger: Option<Instant>,
    /// The hook must leave Alt+PrtScn to Windows while this delay runs.
    delay_pending: Arc<AtomicBool>,
    /// Dropped, it ends the waiting delay's thread before its time ([`App::cancel_delay`]).
    delay_cancel: Option<Sender<()>>,
    /// The number of the delay started last.
    delay_id: u64,
    /// See [`Options::session_locked`].
    session_locked: fn() -> Option<bool>,
    /// See [`Options::session_notices`].
    session_notices: fn(HWND) -> Result<(), WinError>,
    /// The session's notices come: registered.
    session_notices_come: bool,
    /// How many times Windows refused them.
    session_refused: u32,
    /// Whether the session is locked: Facet then shows nothing until the unlock
    /// ([`App::set_locked`]). `None` while Windows does not say: only Facet's own windows
    /// show then, which the lock screen never does.
    locked: Option<bool>,
    held: Held,
    /// The settings file could not be read at the start, nor since: the defaults are in use
    /// with automatic saving off, and no Windows setting is touched.
    settings_unreadable: bool,
    pub(crate) open_with: crate::shell_setup::Live,
    /// It could be read, at the start or since.
    settings_read: bool,
    /// The `last_tool` it named when it was last read, and the one Core gave to be written
    /// since.
    tool_said: (Option<ToolName>, Option<ToolName>),
    frame_memory: FrameMemory,
    /// The last read of the settings file failed.
    settings_failing: bool,
    /// The user was told so, until a good read.
    unreadable_told: bool,
    /// Remember the text actually applied, including pipe reads and retries.
    settings_text: Arc<str>,
    /// The user was told that a choice could not be saved, until the text changes.
    not_saved_told: bool,
    /// Pause or Resume was chosen while it could not be read.
    pause_chosen: bool,
    /// The wrong values of the settings file the user was told of last.
    wrong_told: Vec<String>,
    /// The lines made for it so far: a toast's text is static, so each is made once.
    wrong_lines: Vec<&'static str>,
    /// The captures finished because their overlay was closed, not by the user, that have
    /// not said so yet ([`App::closed_done`]).
    closed: Vec<ClosedCapture>,
    /// For tests: a picture on its way back from the graphics card fails, as a lost device
    /// makes it.
    #[cfg(test)]
    fail_read: bool,
    settings_retries: u8,
    trigger_at: Option<Instant>,
    /// For a trigger from the keyboard hook: the milliseconds from the hook's callback to
    /// the UI thread taking it up (the hop between the two threads), logged with the
    /// capture.
    hook_ms: Option<f64>,
    /// One time for each of Win+Shift+S, R and T. Links can arrive out of order.
    last_hook_trigger: [Option<(Shortcut, Instant)>; 3],
    /// The keyboard hook's routing switches as Core last set them: the overlay's keys (an
    /// overlay open without the focus), and Esc only (a recording's countdown or pending game
    /// foreground acquisition).
    routing: RoutingState,
    /// Optional test stand-in for `keys.routing` so `sync_key_routing` can be exercised in
    /// unit tests without installing a global Windows keyboard hook.
    #[cfg(test)]
    routing_probe: Option<std::rc::Rc<tests::FakeRouting>>,
    /// Preparation while the shortcut's modifiers are held. Even without duplication
    /// (over a game), the raised windows and priorities need the same expiry.
    warm: Warm<Option<WarmDuplication>>,
    /// Only destinations, never duplication sessions. Released at the idle trim.
    spare_pictures: Option<SparePictures>,
    /// Fresh non-fullscreen check captured when `on_prefix(true)` warmed Desktop Duplication,
    /// reused inside `capture()` if `S` follows within 100 ms on the same foreground window.
    warm_fs_check: Option<PrefixCheck>,
    /// When the renderer gives back the memory it keeps between drawings.
    idle_trim: IdleTrim,
    /// When the Win+Shift prefix warms the overlay's first frame.
    prefix_warm: PrefixWarm,
    /// The open editor windows, each on its own picture ("Mark up").
    editors: Vec<Editor>,
    /// The pictures pinned to the screen.
    pins: PinManager,
    /// The pin the next [`App::deliver`] reads the picture back for (auto-save and the pin's
    /// PNG; no clipboard), set just before it.
    pin_delivery: Option<PinId>,
    /// The next [`App::deliver`] is an instant capture with no overlay (PrtScn or
    /// Alt+PrtScn): a toast and a card still showing stay for the new ones to take their
    /// places. Set just before it.
    instant_delivery: Option<InstantRequest>,
    /// A wake message ([`Mailbox::waker`]) was handled on this turn of [`App::run`]: what it
    /// woke the loop for may be done, so the loop looks again instead of waiting.
    woken: bool,
    /// Pictures pinned from an editor, on their way back from the graphics card for the
    /// pin's PNG ([`App::poll_pin_flattens`]).
    pin_flattens: Vec<PinWork>,
    /// Pin "Save as" keeps the existing PNG even if the pin closes before the reply.
    pin_saves: Vec<(u64, Kept)>,
    /// The count of the next pin's "Save as" job.
    next_pin_save: u64,
    /// Core asking the editors with unsaved edits, one after the other, before it quits or
    /// the session ends ([`App::advance_unsaved`]).
    unsaved_round: Option<UnsavedRound>,
    /// The renderer the overlay and the editors share (none without windows).
    renderer: Option<Rc<Renderer>>,
    /// A retry on hardware after the display returns while Core is on WARP.
    device_retry: DeviceRetry,
    /// Its [`Renderer::generation`] the windows last followed ([`App::follow_device`]).
    device_generation: u64,
    /// Shows the Windows notification after a capture; none in this run: the card only.
    notifier: Option<Box<dyn Notifier>>,
    /// The captures a click on their notification can still open.
    kept: KeptCaptures,
    /// This run's name in the notifications' click arguments ([`crate::notify::launch_args`]).
    session: String,
    /// The data folder: the recordings' thumbnails go in its `notifications` folder.
    data_dir: PathBuf,
    /// The screen recording: the helper, and where the recording is.
    recorder: Recorder,
    /// The clips a click on their notification can still open, newest last.
    clips: std::collections::VecDeque<(u64, PathBuf)>,
    /// The recording's corner card showing (or asked for, in a run without windows): its
    /// clip number and what it says.
    clip_card: Option<(u64, PreviewNote)>,
    /// How a recording's folder and Copy buttons reach Explorer and the clipboard.
    reveal: RevealFn,
    copy_file: CopyFileFn,
    display_hold: DisplayHoldFn,
    /// The display is held on ([`App::sync_display_hold`]).
    display_held: bool,
    /// Reads whether a full-screen app/game is in front ([`Options::full_screen_check`]).
    full_screen_check: fn() -> FullScreenCheck,
    /// Reads the active window's visible frame for Alt+PrtScn ([`crate::window_copy::active_window_frame`]).
    active_window_frame: fn(isize) -> Option<Rect>,
    copy_image: CopyImageFn,
    png_copies: Rc<PngCopies>,
    quit: bool,
    update_quit: bool,
}

macro_rules! remember_setting {
    ($app:expr, $section:ident.$key:ident, $value:expr $(, $after:block)?) => {{
        let value = $value;
        $app.remember(|s| s.$section.$key = value);
        $($after)?
        $app.write_setting(stringify!($section), stringify!($key), value.to_string(), move |s| {
            s.$section.$key == value
        });
    }};
}

impl App {
    /// Starts Core with the given parts ([`Options::core`] in the product): settings from
    /// `settings_path`, the journal in `data_dir`. A settings file that is missing or cannot
    /// be read gives the defaults; Core never stops for it.
    ///
    /// First run is decided here, once, from the file as it is before anything
    /// writes it ([`snip_settings::first_run`]). Until it is done Core takes no key, changes
    /// no Windows setting and starts the first-run page (`facet-ui.exe first-run`); captures
    /// asked for by command line still work.
    pub fn start_with(
        settings_path: PathBuf,
        data_dir: PathBuf,
        options: Options,
    ) -> Result<App, WinError> {
        // Where the start's time goes, for the `Core started` line.
        let begun = Instant::now();
        let (mut renderer_ms, mut overlay_ms) = (None, None);
        let Options {
            keys,
            windows,
            store,
            system_changes,
            freeze,
            tray: tray_factory,
            ran_before,
            first_run_page,
            ui,
            notifier,
            video,
            core_pipe,
            reveal,
            copy_file,
            display_hold,
            full_screen_check,
            session_locked,
            session_notices,
        } = options;
        let _ = std::fs::create_dir_all(&data_dir);
        crate::record_flow::sweep_temporary_soon(&data_dir);
        let settings_dir = settings_path.parent().map(Path::to_path_buf);
        if let Some(dir) = &settings_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        if windows {
            snip_win::set_dpi_awareness()?;
        }
        let hwnd = create_core_window()?;
        // SAFETY: our own window, on this thread; no callback, so WM_TIMER is posted to it.
        // If it fails, the sweeps at start and at each recording still run.
        unsafe {
            SetTimer(
                Some(hwnd),
                SWEEP_TIMER,
                crate::record_flow::SWEEP_EVERY.as_millis() as u32,
                None,
            )
        };
        let (tx, events) = mpsc::channel();
        let mailbox = Mailbox {
            tx,
            hwnd: hwnd.0 as isize,
            watch: Watch::default(),
        };

        let session = session_name();
        let audio_start = crate::vblank_guard::qpc_now();
        let video_mailbox = mailbox.clone();
        let notifier = {
            let (mb, refused) = (mailbox.clone(), mailbox.clone());
            notifier(
                &data_dir,
                &session,
                Arc::new(move |args: String| mb.send(Event::Notification(args))),
                Box::new(move |n| refused.send(Event::NotificationReturned(n))),
            )
        };

        let AtStart {
            baseline,
            settings,
            first_run_done,
            last_tool,
            mut file,
        } = settings_at_start(&settings_path, ran_before);
        let settings_unreadable = file.unreadable.is_some();
        let journal_path = data_dir.join("journal.toml");
        // The recording helper is told the folders this run uses (the old snip ones while
        // they cannot move): it never looks for them itself.
        let helper_folders = crate::video_helper::folder_args(&data_dir, &settings_path);
        let journal = match Journal::open(&journal_path) {
            Ok(j) => Some(j),
            Err(e) => {
                error!("journal: cannot open: {e}; Windows settings are left alone");
                None
            }
        };
        if !system_changes {
            info!("system changes off: no Windows setting is changed");
        }
        let system = System {
            journal,
            store,
            apply: system_changes,
            notify_shell: windows,
            exited: false,
        };
        let system = Rc::new(RefCell::new(system));

        // One renderer, one graphics device, for the overlay and every editor window (a second device cost ~25 MB and ~30 ms of the start).
        let (overlay, renderer) = if windows {
            let made = snip_win::monitors().and_then(|layout| {
                let t = Instant::now();
                let renderer = Rc::new(Renderer::new(snip_render::Backend::Hardware)?);
                renderer_ms = Some(ms_since(t));
                let t = Instant::now();
                let mut overlay = Overlay::prepare_on(&layout, Rc::clone(&renderer))?;
                overlay_ms = Some(ms_since(t));
                let mb = mailbox.clone();
                overlay.set_on_activation_change(move |_| {
                    mb.send(Event::OverlayActivationChanged);
                });
                Ok((overlay, renderer))
            });
            match made {
                Ok((o, r)) => (Some(o), Some(r)),
                Err(e) => {
                    // SAFETY: our own window, made above on this thread.
                    let _ = unsafe { DestroyWindow(hwnd) };
                    return Err(e);
                }
            }
        } else {
            (None, None)
        };

        let mb = mailbox.clone();
        let settings_writer = snip_settings::Writer::start(settings_path.clone(), move || {
            mb.send(Event::Call(Box::new(App::tell_not_saved)));
        });
        let frame_memory = FrameMemory::new(baseline.as_ref().and_then(SettingsRead::frame_style));
        if let Some(reading) = baseline {
            settings_writer.observed(reading);
        }
        let settings_write_gen = Arc::new(AtomicU64::new(0));
        let settings_looks = Arc::new(AtomicU64::new(1));
        let watcher = {
            let mb = mailbox.clone();
            let reloader = SettingsReloader {
                path: settings_path.clone(),
                flusher: settings_writer.flusher(),
                write_gen: Arc::clone(&settings_write_gen),
                looks: Arc::clone(&settings_looks),
            };
            SettingsWatcher::start(&settings_path, move |stop, seen| {
                if let Some(look) = reloader.load(Some((stop, seen)))
                    && !stop.load(Ordering::Acquire)
                {
                    mb.send(Event::SettingsLoaded(look));
                }
            })
        };
        let (watcher, mut reread) = match watcher {
            Some((watcher, read)) => (Some(watcher), read),
            None => {
                warn!("settings: the folder cannot be watched; changes need a restart");
                let read = std::fs::read_to_string(&settings_path).ok().map(Arc::from);
                (None, read)
            }
        };

        // Pause outlasts a restart: Core starts paused when it was paused as it ended.
        let paused = settings.general.paused;
        let mut pins = PinManager::new(PinOptions::default());
        pins.set_hint_shown(settings.screenshots.pin_hint_shown);
        let mut app = App {
            tools: ToolMemory::new(
                settings.screenshots.start_tool,
                settings.screenshots.last_tool,
            ),
            tool_due: None,
            settings_writer,
            microphone_at: audio_start,
            system_sound_at: audio_start,
            settings_write_gen,
            settings_looks,
            settings_look: 0,
            settings_reload_pending: false,
            settings_path,
            settings,
            remembered: None,
            paused,
            use_keys: keys,
            #[cfg(test)]
            ignore_system_closes: false,
            first_run_done,
            ui,
            freeze,
            tray_factory,
            tray: None,
            tray_menu: None,
            ui_warmed: false,
            tray_menu_slot: HostSlot::default(),
            pin_menu: None,
            pin_menu_slot: HostSlot::default(),
            system,
            events,
            mailbox,
            hwnd,
            display_notify: None,
            #[cfg(test)]
            toasts_said: Vec::new(),
            #[cfg(test)]
            test_cards: None,
            #[cfg(test)]
            test_toast: None,
            #[cfg(test)]
            test_save_elsewhere: None,
            keys: Keys::default(),
            applied: Applied::default(),
            deferred: None,
            key_registrations: 0,
            watcher,
            overlay,
            preview: None,
            toast: None,
            toast_slot: HostSlot::default(),
            card_slot: HostSlot::default(),
            waiting: Waiting::default(),
            window_copy: WindowCopyWatch::default(),
            window_copy_hidden: None,
            clipboard_listening: false,
            stage: Stage::Idle,
            reading: None,
            saver: None,
            last: None,
            next_capture: 1,
            next_clip: CLIP_IDS,
            newest_clip: 0,
            captures_started: 0,
            last_ignored_trigger: None,
            delay_pending: Arc::default(),
            delay_cancel: None,
            delay_id: 0,
            locked: None,
            session_locked,
            session_notices,
            session_notices_come: false,
            session_refused: 0,
            held: Held::default(),
            settings_unreadable,
            open_with: Default::default(),
            settings_read: !settings_unreadable,
            tool_said: (last_tool, None),
            frame_memory,
            settings_failing: false,
            unreadable_told: false,
            settings_text: Arc::default(),
            not_saved_told: false,
            pause_chosen: false,
            wrong_told: Vec::new(),
            wrong_lines: Vec::new(),
            closed: Vec::new(),
            #[cfg(test)]
            fail_read: false,
            settings_retries: 0,
            trigger_at: None,
            hook_ms: None,
            last_hook_trigger: [None; 3],
            routing: RoutingState::default(),
            #[cfg(test)]
            routing_probe: None,
            warm: Warm::default(),
            spare_pictures: None,
            warm_fs_check: None,
            idle_trim: IdleTrim::default(),
            prefix_warm: PrefixWarm::default(),
            editors: Vec::new(),
            pins,
            pin_delivery: None,
            instant_delivery: None,
            woken: false,
            pin_flattens: Vec::new(),
            pin_saves: Vec::new(),
            next_pin_save: 0,
            unsaved_round: None,
            device_retry: DeviceRetry::default(),
            device_generation: renderer.as_ref().map_or(0, |r| r.generation()),
            renderer,
            notifier,
            kept: KeptCaptures::default(),
            session,
            recorder: {
                let mb = video_mailbox;
                Recorder::new(
                    video,
                    core_pipe,
                    helper_folders,
                    Arc::new(move |e| mb.send(Event::Video(e))),
                )
            },
            png_copies: Rc::new(PngCopies::new(&data_dir)),
            data_dir,
            clips: std::collections::VecDeque::new(),
            clip_card: None,
            reveal,
            copy_file,
            display_hold,
            display_held: false,
            full_screen_check,
            active_window_frame: if windows {
                crate::window_copy::active_window_frame
            } else {
                |_| None
            },
            copy_image: Box::new(copy_capture),
            quit: false,
            update_quit: false,
        };
        let made_ms = ms_since(begun);
        let t = Instant::now();
        app.install_keys();
        let keys_ms = ms_since(t);
        app.apply_system();
        app.sync_clipboard_listener();
        app.sync_tray();
        // Pick up writes between settings_at_start and watch registration. Keep the
        // first reading on error, just as when the watch could not be started.
        if let Some(text) = file.take_unchanged(&mut reread) {
            // These values are already in use and observed by the writer.
            app.settings_text = text;
        } else if let Some((read, text)) = file.after_watch(reread) {
            app.keep_reading(read, text);
        }
        let t = Instant::now();
        app.prepare_transients();
        let transients_ms = ms_since(t);
        let t = Instant::now();
        if app.overlay.is_some() {
            app.warm_overlay("start");
        }
        let warm_ms = ms_since(t);
        app.start_zones();
        app.schedule_idle_trim();
        SYSTEM.set(Some(Rc::clone(&app.system)));
        MAILBOX.set(Some(app.mailbox.clone()));
        NOTICE_GATE.set(app.notifier.as_ref().and_then(|n| n.gate()));
        SETTINGS_FLUSH.set(Some(app.settings_writer.flusher()));
        // Lock, unlock and disconnect notices for the hidden window (WM_WTSSESSION_CHANGE);
        // power and display broadcasts reach it anyway.
        // Unregistered before the window is destroyed.
        app.watch_the_session();
        // The display turning off (WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE) stops a
        // recording. Only a later return to on may retry a graphics device.
        // A run without windows leaves it out: registering reports the state at once, and
        // with the PC's display off every card of a headless test would wait for it.
        if windows {
            // SAFETY: our own window, on this thread. The call only reads the static GUID.
            // We unregister the notification before destroying this window.
            match unsafe {
                RegisterPowerSettingNotification(
                    HANDLE(app.hwnd.0),
                    &GUID_SESSION_DISPLAY_STATUS,
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
            } {
                Ok(h) => app.display_notify = Some(h),
                Err(e) => warn!("display notices: cannot register ({e})"),
            }
        }
        // After the lock state is known: on the lock screen these wait too.
        app.tell_wrong(&file.wrong);
        match file.unreadable {
            Some(Unreadable::Broken) => app.tell_unreadable(),
            // Tried again for a second before the user hears of it.
            Some(Unreadable::Refused) => app.reload_settings(),
            None => {}
        }
        // After the notices above: a lock from here on stops the recording found.
        app.recorder.ask();
        // A slow graphics warm-up is not a hung capture. Arm every mailbox clone
        // together before announcing that Core can take the first command.
        app.mailbox.watch.start(hwnd);
        // SAFETY: our own window, on this thread; the title is a static string.
        let _ = unsafe { SetWindowTextW(app.hwnd, READY_TITLE) };
        if !app.first_run_done && first_run_page {
            app.open_ui(UiWindow::FirstRun);
        }
        // From the process's creation: the loader, `main`'s checks and logging come before.
        let since_process_ms = snip_win::process_created_unix_us().and_then(|created| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_micros();
            Some(now.checked_sub(created)? as f64 / 1000.0)
        });
        info!(
            run = run_token(),
            version = env!("CARGO_PKG_VERSION"),
            keys = app.use_keys,
            windows = app.overlay.is_some(),
            first_run_done = app.first_run_done,
            renderer_ms,
            overlay_ms,
            made_ms,
            keys_ms,
            transients_ms,
            warm_ms,
            start_ms = ms_since(begun),
            since_process_ms,
            "Core started"
        );
        Ok(app)
    }

    fn ignored_trigger(&mut self, action: Trigger, reason: &'static str) {
        let now = Instant::now();
        if self
            .last_ignored_trigger
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1))
        {
            self.last_ignored_trigger = Some(now);
            info!(?action, reason, "trigger ignored");
        }
    }

    /// Starts a capture for `t`. Ignored while the overlay is open, while a delayed capture
    /// waits, and while Core is paused. `Trigger::Record` is ignored with recording off
    /// (`recording.enabled`), unless it stops the recording under way.
    pub fn on_trigger(&mut self, t: Trigger) {
        self.on_trigger_from(t, None);
    }

    /// [`App::on_trigger`], for a trigger the keyboard hook's callback saw at `hooked`.
    fn on_trigger_from(&mut self, t: Trigger, hooked: Option<Instant>) {
        let now = Instant::now();
        self.trigger_at = Some(now);
        self.hook_ms = hooked.map(|h| snip_capture::ms(now.saturating_duration_since(h)));
        match t {
            // During a recording the key stops it (the helper turns a stop during the
            // countdown into a discard).
            Trigger::Record if !self.paused && self.recorder.active() => {
                self.drop_warm(DropReason::Unused);
                info!("record key: stop");
                self.recorder.send(snip_ipc::VideoRequest::Stop);
            }
            Trigger::Record if self.paused || !self.settings.recording.enabled => {
                self.ignored_trigger(t, if self.paused { "paused" } else { "disabled" });
                self.drop_warm(DropReason::Unused);
            }
            Trigger::Record => self.capture(Start::Record(None)),
            Trigger::Screenshot
            | Trigger::FullScreenNow
            | Trigger::WindowNow
            | Trigger::TextExtractor
            | Trigger::ColorPicker
                if self.paused =>
            {
                self.ignored_trigger(t, "paused");
                self.drop_warm(DropReason::Unused);
            }
            // Not bound then; a hook installed before the settings changed may still fire.
            Trigger::TextExtractor if !self.settings.text.enabled => {
                self.ignored_trigger(t, "disabled");
                self.drop_warm(DropReason::Unused);
            }
            Trigger::Screenshot => self.capture(Start::Overlay(None)),
            Trigger::FullScreenNow | Trigger::WindowNow => {
                let window = (t == Trigger::WindowNow).then_some(0);
                if window.is_some() {
                    self.window_copy.disarm();
                }
                self.capture(Start::Instant(InstantRequest::new(
                    window,
                    snip_output::clipboard_number(),
                )));
            }
            Trigger::TextExtractor => self.capture(Start::TextExtractor),
            Trigger::ColorPicker => self.capture(Start::ColorPicker),
            // No capture: the sessions made ahead are not needed. Not while paused or
            // while a capture is under way.
            Trigger::PinClipboard => {
                self.drop_warm(DropReason::Unused);
                if !self.paused && !self.busy() {
                    self.pin_clipboard();
                }
            }
        }
    }

    // ---------- Duplication sessions made ahead ----------

    /// The screenshot key's modifiers are held alone (`held`), or no longer. Held, the
    /// Desktop Duplication sessions for every monitor are made now, on this thread, which
    /// owns the device; no frame is taken, so the freeze at S still gets the screen as it is
    /// then. Not while a capture is under way or Core is paused, not on the lock screen,
    /// and not over a full-screen app. Under the same rules, after a quiet spell, the
    /// overlay's first frame is painted ahead off-screen ([`prefix_warm`]).
    fn on_prefix(&mut self, held: bool) {
        if !held {
            self.drop_warm(DropReason::Released);
            return;
        }
        if self.warm.deadline().is_some() {
            return;
        }
        let checked_at = Instant::now();
        let ready = !self.paused
            && !self.busy()
            && self.overlay.is_some()
            && snip_win::desktop_is_interactive();
        let fg_now = {
            // SAFETY: plain Win32 query returning the current foreground HWND (or null).
            unsafe { GetForegroundWindow() }.0 as isize
        };
        let check = ready.then(self.full_screen_check);
        let full_screen_app = check
            .as_ref()
            .is_some_and(FullScreenCheck::is_full_screen_app);
        if full_screen_app {
            debug!("warm duplication skipped: full-screen app in front");
        }
        // Holding Win+Shift over a game must not disturb Independent Flip or submit GPU work.
        let allowed = ready && !full_screen_app;
        let paint = allowed && self.prefix_warm.on_prefix(Instant::now());
        let overlay = &mut self.overlay;
        let mut make_sessions = || {
            if !allowed {
                return None;
            }
            let layout = snip_win::monitors().ok()?;
            let device = overlay.as_mut()?.device().ok()?;
            let mut warm = WarmDuplication::make(&device, &layout);
            // A previous overlay can still be fading. Preparation only takes
            // ownership of matching textures. The freeze overwrites them later.
            if !warm.is_empty()
                && let Some(spare) = self.spare_pictures.take()
            {
                warm = spare.attach(Some(warm));
            }
            // The textures their frames go into, too: the first frame need not wait for a new
            // texture's first use on the graphics card.
            let pictures = warm.make_pictures(&layout);
            info!(
                sessions = warm.len(),
                pictures,
                monitors = layout.monitors().len(),
                made_ms = snip_capture::ms(warm.took()),
                "warm-up: duplication sessions made ahead"
            );
            (!warm.is_empty()).then_some(warm)
        };
        let made = self
            .warm
            .on_held(ready, Instant::now(), || Some(make_sessions()));
        // A release can be in this same batch, before the next idle check.
        // The sessions can have full-size pictures even when paint is skipped.
        if self.warm.has_sessions() {
            self.idle_trim.mark_used();
        }
        // After the sessions, which the freeze needs first: the first frame's painting.
        if paint && let Some(overlay) = self.overlay.as_mut() {
            let (mode, quick_markup) = capture_choices(
                Start::Overlay(None),
                self.remembered,
                &self.settings.screenshots,
            );
            match overlay.prefix_warm(mode, quick_markup) {
                Ok(ms) => {
                    info!(ms, "warm-up: first frame painted ahead at the prefix");
                    // What it made again is given back after the idle delay if no capture
                    // follows (Win+Shift starts Windows' own shortcuts too).
                    self.idle_trim.mark_used();
                }
                Err(why) => debug!(why, "warm-up: first frame not painted at the prefix"),
            }
        }
        // The overlay's hidden windows to the top now, so its show moves nothing in the Z
        // order; first, so the pins' chromes lent next ride above them.
        if ready
            && let Some(o) = self
                .overlay
                .as_mut()
                .filter(|o| !o.is_open() && !o.is_fading())
        {
            let raised = o.raise_ahead();
            // And the priorities its show would take on the way to the first frame, plus any
            // invalidated CPU-only system look settings (safe over full-screen games).
            let boosted = o.boost_ahead();
            let look_warmed = o.warm_system_look();
            debug!(
                raised,
                boosted, look_warmed, "warm-up: the overlay's hidden windows raised at the prefix"
            );
        }
        // The pins' chromes lent to the overlay's hidden windows now, off the open's path.
        if ready
            && self.pins.count() > 0
            && let Some(o) = self
                .overlay
                .as_ref()
                .filter(|o| !o.is_open() && !o.is_fading())
        {
            self.pins.lend_ahead(&o.windows_for(&o.layout()));
        }
        self.warm_fs_check = if allowed && let Some(c) = check {
            Some(PrefixCheck {
                started: checked_at,
                foreground: fg_now,
                screen: c,
            })
        } else {
            None
        };
        // Don't keep a boost without an expiry.
        if made && !self.set_timer(WARM_TIMER, warm::LIFE) {
            self.drop_warm(DropReason::Unused);
        }
    }

    // ---------- The first overlay, warmed ahead ----------

    /// Does ahead what the first capture after Core starts, or after a display change,
    /// would otherwise do cold, off any capture's path: the queries
    /// the capture and its show make, one set of Desktop Duplication sessions made and
    /// dropped (no frame taken), and the overlay's queries warmed ([`Overlay::warm_up`]).
    /// One log line says what it cost.
    fn warm_overlay(&mut self, why: &'static str) {
        if self.busy() || !snip_win::desktop_is_interactive() {
            info!(
                why,
                "warm-up: skipped; a capture is under way or the desktop is not the user's"
            );
            return;
        }
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        let started = Instant::now();
        let _ = snip_win::full_screen_game_monitor();
        let check_ms = ms_since(started);
        let duplication = Instant::now();
        let (layout, device) = (snip_win::monitors(), overlay.device());
        let sessions = match (&layout, &device) {
            (Ok(layout), Ok(device)) => WarmDuplication::make(device, layout).len(),
            _ => 0,
        };
        let duplication_ms = ms_since(duplication);
        // With an HDR monitor, the first HDR capture's converter (shaders, a context state),
        // made here rather than on that capture's key path; kept as that capture would.
        let hdr = Instant::now();
        let hdr_converter = match (&layout, &device) {
            (Ok(layout), Ok(device)) if layout.monitors().iter().any(|m| m.hdr) => {
                Some(snip_capture::warm_hdr(device))
            }
            _ => None,
        };
        let hdr_ms = ms_since(hdr);
        let queries_ms = overlay.warm_up();
        info!(
            why,
            queries_ms = check_ms + queries_ms,
            duplication_ms,
            sessions,
            hdr_converter,
            hdr_ms,
            total_ms = ms_since(started),
            "warm-up: overlay"
        );
    }

    fn set_timer(&self, id: usize, after: Duration) -> bool {
        let ms = u32::try_from(after.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: our window on this thread. With no callback it receives WM_TIMER.
        unsafe { SetTimer(Some(self.hwnd), id, ms, None) != 0 }
    }

    fn kill_timer(&self, id: usize) {
        // SAFETY: our window on this thread. An absent timer is harmless.
        let _ = unsafe { KillTimer(Some(self.hwnd), id) };
    }

    /// The display changed: [`LAYOUT_TIMER`] is set (again), so the overlay is made for
    /// the new monitors and warmed once the changes stop.
    fn schedule_layout_warm(&self) {
        if self.overlay.is_none() {
            return;
        }
        // On failure the next capture makes the windows cold.
        self.set_timer(LAYOUT_TIMER, LAYOUT_SETTLE);
    }

    /// [`LAYOUT_TIMER`] fired: the windows are made again when the monitors changed or
    /// they were retired ([`Overlay::retired`]), then warmed. While a capture is under way,
    /// the overlay fades out or a device change waits for a prefix, it fires again later.
    fn on_layout_timer(&mut self) {
        if self.busy()
            || self.overlay.as_ref().is_some_and(Overlay::is_fading)
            || self.device_retry.waits_for_prefix(&self.warm)
        {
            return;
        }
        self.kill_timer(LAYOUT_TIMER);
        self.retry_display_device();
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        let retired = overlay.retired();
        let mut why = "display change";
        if let Ok(layout) = snip_win::monitors()
            && (layout != overlay.layout() || retired)
        {
            if retired {
                why = "retired windows";
            }
            if let Err(e) = overlay.rebuild(&layout) {
                // The next capture makes the windows itself, cold.
                warn!(why, "warm-up: cannot make the overlay's windows: {e}");
                return;
            }
        }
        self.warm_overlay(why);
        self.idle_trim.mark_used();
    }

    /// The warm-up timer fired: drops the sessions if they are old enough.
    fn on_warm_timer(&mut self) {
        match self.warm.on_tick(Instant::now()) {
            Some((sessions, kept)) => {
                self.warm_fs_check = None;
                self.finish_prefix(sessions, kept, DropReason::Expired);
            }
            None if self.warm.deadline().is_none() => self.kill_timer(WARM_TIMER),
            // Fired early: it fires again.
            None => {}
        }
    }

    /// A binding ends the prefix silently. If it didn't open the overlay (for example
    /// Win+Shift+R stopped a recording), no later key-up will put these back.
    fn release_prefix(&mut self) {
        if self.pins.lent_ahead() {
            self.pins.uncover();
        }
        if let Some(o) = self
            .overlay
            .as_mut()
            .filter(|o| !o.is_open() && !o.is_fading())
        {
            o.undo_raise_ahead();
            o.drop_boost_ahead();
        }
    }

    /// Keep at most one capture's destinations and only while they can
    /// be released by the usual idle timer.
    fn keep_pictures(&mut self, pictures: Option<SparePictures>) {
        if pictures.is_some() && self.editors.is_empty() && !self.recorder.active() {
            self.spare_pictures = pictures;
            self.idle_trim.mark_used();
        }
    }

    /// Drops the sessions for a capture that didn't follow.
    fn drop_warm(&mut self, reason: DropReason) {
        self.warm_fs_check = None;
        if reason == DropReason::Changed {
            self.spare_pictures = None;
        }
        if let Some((sessions, kept)) = self.warm.release(Instant::now()) {
            self.finish_prefix(sessions, kept, reason);
        }
    }

    fn finish_prefix(
        &mut self,
        sessions: Option<WarmDuplication>,
        kept: Duration,
        reason: DropReason,
    ) {
        if let Some(sessions) = sessions.filter(|_| reason != DropReason::Changed) {
            self.keep_pictures(sessions.into_pictures());
        }
        self.kill_timer(WARM_TIMER);
        self.release_prefix();
        info!(
            ?reason,
            kept_ms = snip_capture::ms(kept),
            "warm-up: prefix released"
        );
    }

    /// Reads the settings file again and applies it, on this thread, by the path the folder
    /// watcher and snip-ui's `SettingsChanged` take off it ([`SettingsReloader::load`], then
    /// [`App::apply_reloaded_settings`]). On any error (half-written, garbage, locked, gone)
    /// the last good settings stay; a file that cannot be opened is tried again a few times.
    pub fn on_settings_file_changed(&mut self) {
        if let Some(look) = self.settings_reloader().load(None) {
            self.apply_reloaded_settings(look);
        }
    }

    /// Registers again each hotkey another program held when it was last tried, so a key
    /// works once that program has let it go, its binding unchanged. Runs on
    /// `SettingsChanged` and on each Status request; it costs one
    /// `RegisterHotKey` per failed key, nothing when none failed. Not while paused, during
    /// a capture (its keys wait for its end) or until first run is done.
    pub(crate) fn retry_failed_keys(&mut self) {
        if !self.use_keys
            || self.paused
            || !self.first_run_done
            || self.capture_in_progress()
            || self.keys.failed().is_empty()
        {
            return;
        }
        for i in 0..self.keys.hotkeys.len() {
            let h = &self.keys.hotkeys[i];
            if h.held.is_some() {
                continue;
            }
            let (shortcut, trigger) = (h.shortcut, h.trigger);
            self.key_registrations += 1;
            let mb = self.mailbox.clone();
            let binding = vec![(shortcut, trigger)];
            let held = HotKeys::register(binding, move |t| mb.send(Event::Trigger(t, None))).ok();
            if held.is_some() {
                info!("hotkey {shortcut} is free now and registered");
            }
            self.keys.hotkeys[i].held = held;
        }
        self.applied.failed_shortcuts = self.keys.failed();
    }

    /// The settings in use: the last good ones read.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// What the last [`App::apply`] did. Its failed keys are the ones failing now: none while
    /// paused, when no key is registered.
    pub fn last_applied(&self) -> &Applied {
        &self.applied
    }

    /// How many times a key was registered with Windows since start (each hotkey, and the
    /// keyboard hook once for all its keys); for tests.
    pub fn key_registrations(&self) -> u64 {
        self.key_registrations
    }

    /// Whether Core has been told to end (`snip quit`, the tray's Quit); for tests.
    pub fn quit_requested(&self) -> bool {
        self.quit
    }

    /// Whether Core is paused: the keys are Windows' again.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Whether first run is done: until it is, Core takes no key and changes
    /// no Windows setting.
    pub fn first_run_done(&self) -> bool {
        self.first_run_done
    }

    /// How many triggers were taken up (not ignored) since start; for tests.
    pub fn captures_started(&self) -> u64 {
        self.captures_started
    }

    /// The overlay, when Core has windows; for tests.
    pub fn overlay(&self) -> Option<&Overlay> {
        self.overlay.as_ref()
    }

    pub(crate) fn request_screenshot(&mut self, mode: Option<ModeName>, delay: Option<u8>) {
        match delay {
            Some(seconds) if !self.busy() => {
                self.delay_pending.store(true, Ordering::Release);
                if let Some(routing) = &self.keys.routing {
                    routing.refresh_window_key();
                }
                self.delay_id += 1;
                let id = self.delay_id;
                let mb = self.mailbox.clone();
                let (cancel, cancelled) = mpsc::channel::<()>();
                self.delay_cancel = Some(cancel);
                let spawned =
                    std::thread::Builder::new()
                        .name("snip-delay".into())
                        .spawn(move || {
                            let wait = Duration::from_secs(u64::from(seconds));
                            if cancelled.recv_timeout(wait) == Err(RecvTimeoutError::Timeout) {
                                mb.send(Event::DelayOver(mode, id));
                            }
                        });
                if spawned.is_err() {
                    self.cancel_delay();
                    warn!("delay: cannot start the timer");
                }
            }
            Some(_) => {}
            None => {
                self.trigger_at = Some(Instant::now());
                self.hook_ms = None;
                self.capture(Start::Overlay(mode));
            }
        }
    }

    /// Acts on a command line forwarded by a later launch, or given to this one.
    pub fn on_command(&mut self, command: Command) {
        self.watch_work(Work::REQUEST);
        match command {
            // Started again while first run isn't done: the Welcome page comes back, so
            // Facet never waits silently for it.
            Command::Start => {
                if !self.first_run_done {
                    self.open_ui(UiWindow::FirstRun);
                }
            }
            Command::Capture { mode, delay } => {
                self.request_screenshot(mode.map(crate::command::name_from_mode), delay)
            }
            Command::Record { mode } => {
                if let Err(why) = self.record_request(mode) {
                    info!(why, "record: not opened");
                }
            }
            Command::Pause => self.set_paused(true),
            Command::Resume => self.set_paused(false),
            // Each modified editor asks first; Core quits once they are answered, and a
            // cancel keeps it running.
            Command::Quit => self.ask_unsaved_editors(true),
            Command::Link(request) => self.on_link(request, Instant::now()),
            Command::Screenclip(Switch::On) => self.set_always(true),
            Command::Screenclip(Switch::Off) => self.set_always(false),
            // The launch prints it itself; nothing for Core to do.
            Command::Screenclip(Switch::Status) => {}
            // A launch starts the helper itself; this is for one handed over to Core.
            Command::Window(window) => self.open_ui(window),
            Command::Open(path) => self.open_picture_command(path),
            Command::Shell(action) => {
                if let Err(why) = action.run(self, App::external_clip) {
                    self.problem_toast(why);
                }
            }
            // Its own launch does the work, after ending Core; one handed over is dropped.
            Command::UninstallCleanup => info!("uninstall-cleanup: not done by Core"),
        }
    }

    /// Tells the user that Core's pipe still cannot listen ([`crate::ipc_server::NO_PIPE`]).
    pub(crate) fn tell_no_pipe(&mut self) {
        self.problem_toast(crate::ipc_server::NO_PIPE);
    }

    /// Starts the windows helper's `window` ([`Options::ui`]); a failure is logged.
    fn open_ui(&self, window: UiWindow) {
        if let Err(e) = (self.ui)(window) {
            warn!(?window, "facet-ui: cannot start it: {e}");
        }
    }

    /// An `ms-screenclip:` link Windows opened in snip, at `now`: a key the
    /// keyboard hook could not see, over an administrator window. It starts what the key
    /// would have, under the same rules (nothing while paused). Ignore a Windows key link
    /// soon after the hook took that same combination.
    fn on_link(&mut self, request: ClipRequest, now: Instant) {
        if self.paused {
            return;
        }
        if self
            .last_hook_trigger
            .iter()
            .flatten()
            .any(|&(key, seen)| request.shortcut == Some(key) && link_is_echo(Some(seen), now))
        {
            info!(?request.kind, "link: the keyboard hook already took this press");
            return;
        }
        info!(?request.kind, "link: a key the keyboard hook could not see");
        if let Some(key) = request.shortcut
            && let Some(&(_, trigger)) = self.keys.hooked.iter().find(|(k, _)| *k == key)
        {
            // A Windows key can have been reassigned to a different tool.
            // Any program can also send this link. Never expose clipboard
            // contents or take an instant picture on its authority.
            match trigger {
                Trigger::Screenshot
                | Trigger::Record
                | Trigger::TextExtractor
                | Trigger::ColorPicker => self.on_trigger(trigger),
                Trigger::PinClipboard | Trigger::WindowNow | Trigger::FullScreenNow => {
                    info!("link: this shortcut needs a direct key press")
                }
            }
            return;
        }
        match request.kind {
            ClipKind::Screenshot if request.mode.is_none() && request.delay_seconds == 0 => {
                self.on_trigger(Trigger::Screenshot);
            }
            // A link that names a mode or a delay is no key: it waits for a selection.
            ClipKind::Screenshot => {
                let mode = link_mode(
                    request.mode,
                    self.remembered
                        .map(|(m, _)| crate::command::name_from_mode(m)),
                    self.settings.screenshots.mode,
                );
                let delay = (request.delay_seconds > 0).then_some(request.delay_seconds);
                self.request_screenshot(Some(mode), delay);
            }
            ClipKind::TextExtractor => self.on_trigger(Trigger::TextExtractor),
            // Win+Shift+R is not Facet's then, but the link is: it says why
            // nothing happens, as a Record request does.
            ClipKind::Recording if !self.settings.recording.enabled => {
                info!("link: recording is off");
                self.drop_warm(DropReason::Unused);
                let area = self.toast_area();
                self.show_toast(
                    area,
                    ToastSays::Say(snip_render::ToastKind::Note, RECORDING_OFF),
                );
            }
            ClipKind::Recording => self.on_trigger(Trigger::Record),
            ClipKind::Other => info!("link: asks for nothing Facet does"),
        }
    }

    /// `snip screenclip on|off`: writes `[shortcuts] always_win_shift_s` and applies it
    /// (through [`App::apply`]). Applied also when the file already said so, since
    /// the user asked; not when the file could not be written.
    fn set_always(&mut self, on: bool) {
        let was = self.settings.shortcuts.always_win_shift_s;
        if was != on {
            let value = if on { "true" } else { "false" };
            self.write_setting("shortcuts", "always_win_shift_s", value, move |s| {
                s.shortcuts.always_win_shift_s == on
            });
            self.reload_settings();
        } else if self.first_run_done {
            let status = self.system.borrow_mut().screenclip(on);
            self.show_user_step(status);
        }
    }

    /// After the switch changed: when only the user can finish it (choosing the program for
    /// `ms-screenclip:` links), the step is logged and Windows Settings opens at Default apps.
    /// Not in a run without windows (tests).
    fn show_user_step(&self, status: Option<AlwaysStatus>) {
        let Some(AlwaysStatus::NeedsUserStep(step)) = status else {
            return;
        };
        info!(
            step,
            "always use Facet for Win+Shift+S: a step for the user"
        );
        if self.overlay.is_none() {
            return;
        }
        if let Err(e) = snip_win::open_address(screenclip::DEFAULT_APPS_PAGE) {
            warn!("cannot open Default apps: {e}");
        }
    }

    /// Runs this thread's messages until `quit` or the end of the session, then cleans up.
    ///
    /// While the overlay, the corner preview or the toast animates, the loop also waits for
    /// their displays to take the next frame (see [`App::animation_turn`]); otherwise it
    /// only waits for messages. A capture's picture is taken from the graphics card on the
    /// first turn it is ready ([`App::poll_reading`]); with nothing animating, the loop looks
    /// again every [`READ_POLL`] meanwhile, or sleeps until the copy thread wakes it once
    /// that copies the picture ([`read_poll_mode`]). So does a scan's on the overlay
    /// ([`Overlay::poll_text`]). Its toast and card show on turns of their own,
    /// once the copy has answered, over the overlay's exit fade ([`next_show`]).
    pub fn run(&mut self) {
        // Run after the launch command. No registry access on the capture thread.
        if !cfg!(any(test, feature = "test-hooks")) {
            self.open_with.notify = Some(self.handle());
            self.handle().post(|app| {
                if !app.settings_unreadable {
                    app.open_with.apply(Some(app.settings.general.open_with));
                }
            });
        }
        // A key's trigger waits for this thread to take it up, so under load (a build on
        // every core) it should not queue behind normal threads. ABOVE_NORMAL, one step:
        // this thread also paints and follows drags, and raising it further would let a
        // long paint hold off other normal programs' threads. It costs nothing while it
        // waits, which is all it does between messages and frames. A failure leaves the
        // normal priority. Only the real loop raises it; tests call `run_pending`.
        // SAFETY: the pseudo-handle of this thread.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
        let mut msg = MSG::default();
        let mut waits = Vec::new();
        while !self.quit {
            self.watch_work(Work::FRAME);
            self.woken = false;
            self.poll_reading(false);
            self.poll_pin_flattens();
            // Scan text's pixels, read back the same way, go to the recogniser.
            if let Some(overlay) = self.overlay.as_mut() {
                overlay.poll_text();
            }
            self.show_waiting();
            if self.collect_frame_waits(&mut waits) {
                if !self.animation_turn(&waits) {
                    break;
                }
                continue;
            }
            let text_reading = self.overlay.as_ref().is_some_and(Overlay::text_reading);
            if self.reading.is_some() || text_reading || !self.pin_flattens.is_empty() {
                // Nothing animates to turn the loop: answer what waits, then look again.
                if !self.pump() {
                    break;
                }
                // Only the capture's copy wakes the loop; the others are looked at again.
                let copying = self.reading.as_ref().is_some_and(Reading::copying)
                    && !text_reading
                    && self.pin_flattens.is_empty();
                let elapsed = self.reading.as_ref().map(|r| r.started.elapsed());
                match read_poll_mode(elapsed, copying) {
                    ReadPoll::Yield => std::thread::yield_now(),
                    ReadPoll::Sleep(d) => std::thread::sleep(d),
                    // A wake (the copy thread's, perhaps) was taken by `pump` after this
                    // turn's look: a wait would not see it again, so look once more.
                    ReadPoll::Wait(_) if self.woken => {}
                    ReadPoll::Wait(ms) => {
                        let waiting = crate::turn_watch::wait_begins();
                        // A wake posted since the last look is still queued and ends it at
                        // once.
                        let _ = self.wait_messages(ms);
                        crate::turn_watch::wait_ends(waiting);
                    }
                }
                // The lens's moment, if it came meanwhile: a look, no wait (a wait above
                // took it already).
                if self.lens_clock_set() {
                    let _ = self.wait_messages(0);
                }
                continue;
            }
            if self.next_waiting().is_some() {
                // More to show and nothing animates: look at the queue without waiting.
                if !self.pump() {
                    break;
                }
                continue;
            }
            // Wake when the toast's hold ends unless a message wakes the loop sooner.
            if let Some(leave_at) = self.toast.as_ref().and_then(Toast::hold_ends_at) {
                let ms = snip_render::window::hold_wait_ms(leave_at, Instant::now());
                let wait = self.wait_messages(ms);
                if wait == WAIT_TIMEOUT {
                    let late = Instant::now().saturating_duration_since(leave_at);
                    if late > TOAST_LATE {
                        warn!(
                            late_ms = late.as_millis(),
                            "transient: the toast leaves late"
                        );
                    }
                }
                if !self.pump() {
                    break;
                }
                continue;
            }
            if self.lens_clock_set() {
                // The overlay's lens has a moment coming: the wait ends at it, on time.
                let waiting = crate::turn_watch::wait_begins();
                let _ = self.wait_messages(INFINITE);
                crate::turn_watch::wait_ends(waiting);
                if !self.pump() {
                    break;
                }
                continue;
            }
            self.watch_work(Work::IDLE);
            let waiting = crate::turn_watch::wait_begins();
            // SAFETY: `msg` is a live local; the loop ends on WM_QUIT (0) or an error (-1).
            let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            crate::turn_watch::wait_ends(waiting);
            if got.0 <= 0 {
                break;
            }
            self.handle_message(&msg);
        }
        self.shutdown();
    }

    /// Whether the overlay's lens clock is set ([`Overlay::lens_clock`]): a wait of the
    /// loop with nothing animating waits on it too ([`App::wait_messages`]).
    fn lens_clock_set(&self) -> bool {
        self.overlay
            .as_ref()
            .is_some_and(|o| o.lens_clock().is_some())
    }

    /// Waits up to `ms` (`INFINITE`: no limit) for a message, or for the overlay's lens
    /// clock while it is set; when the clock ends the wait, the lens's moment comes now
    /// ([`Overlay::on_lens_clock`]). What ended the wait.
    fn wait_messages(&mut self, ms: u32) -> WAIT_EVENT {
        let clock = self.overlay.as_ref().and_then(Overlay::lens_clock);
        // SAFETY: the clock's handle is the overlay's, open while it lives, and nothing
        // runs during the wait to close it; with none, a plain wait for messages.
        let wait = unsafe {
            MsgWaitForMultipleObjectsEx(
                clock.as_ref().map(std::slice::from_ref),
                ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if clock.is_some()
            && wait == WAIT_OBJECT_0
            && let Some(overlay) = self.overlay.as_mut()
        {
            overlay.on_lens_clock();
        }
        wait
    }

    /// Populates `waits` with the unique handles to wait on for the next animation frame of
    /// the overlay, the corner preview, the toast, the tray menu and the open editors; returns
    /// `false` when none moves. Reuses `waits`'s allocation across 240 Hz frames. Valid until
    /// the next message is handled.
    fn collect_frame_waits(&self, waits: &mut Vec<HANDLE>) -> bool {
        waits.clear();
        let mut active = self
            .overlay
            .as_ref()
            .is_some_and(|o| o.push_frame_waits(waits));
        let windows = [
            self.preview.as_ref().and_then(Preview::frame_waits),
            self.toast.as_ref().and_then(Toast::frame_waits),
            self.tray_menu
                .as_ref()
                .and_then(TrayMenuWindow::frame_waits),
            self.pin_menu.as_ref().and_then(|m| m.1.frame_waits()),
        ];
        let editors = self
            .editors
            .iter()
            .filter_map(Editor::frame_waits)
            .map(Some);
        for handle in windows.into_iter().flatten().chain(editors) {
            active = true;
            if let Some(h) = handle
                && !waits.contains(&h)
            {
                waits.push(h);
            }
        }
        active
    }

    /// One turn of the loop while the overlay, the preview or the toast animates: waits for
    /// a message or for one of `waits` (a display ready for the next frame), handles every
    /// waiting message first, then paints the frame. During a drag of the selection, a turn
    /// woken by a frame signal paints the overlay's frame first and handles the messages
    /// right after ([`paints_first`]). Input is never queued behind a frame for longer than
    /// one: at most one frame is painted between two looks at the queue, and none is waited
    /// for while input waits.
    /// `false` on WM_QUIT.
    fn animation_turn(&mut self, waits: &[HANDLE]) -> bool {
        let limit_ms = if self.reading.is_some() || !self.pin_flattens.is_empty() {
            1
        } else {
            FRAME_WAIT_LIMIT_MS
        };
        let waiting = crate::turn_watch::wait_begins();
        // SAFETY: `waits` are handles owned by the overlay's, the preview's and the toast's
        // targets; no message was handled since `frame_waits` gave them, so none was closed.
        let wait = unsafe {
            MsgWaitForMultipleObjectsEx(Some(waits), limit_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        crate::turn_watch::wait_ends(waiting);
        let woke = Instant::now();
        let woke_qpc = (frame_trace::on() || frame_trace::editor_on()).then(vblank_guard::qpc_now);
        let signalled = wait
            .0
            .checked_sub(WAIT_OBJECT_0.0)
            .and_then(|i| waits.get(i as usize))
            .copied();
        let messages_only = wait.0 == WAIT_OBJECT_0.0 + waits.len() as u32;
        let first = paints_first(
            signalled.is_some(),
            self.overlay
                .as_ref()
                .is_some_and(|o| o.catches_up() || o.watching() || o.entrance_paints_first()),
        );
        if first && let Some(overlay) = self.overlay.as_mut() {
            let turn = FrameTurn {
                woke,
                woke_qpc,
                messages: 0,
                handling: Duration::ZERO,
            };
            overlay.on_frame_timed(signalled, turn);
        }
        let mut msg = MSG::default();
        let mut messages = 0u32;
        let mut needs_drain = false;
        // SAFETY: `msg` is a live local; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            self.dispatch_message(&msg);
            if is_high_freq_pointer_msg(msg.message) {
                needs_drain = true;
            } else {
                self.drain();
                needs_drain = false;
            }
            messages = messages.saturating_add(1);
        }
        if needs_drain {
            self.drain();
        }
        let handling = woke.elapsed();
        if messages_only || self.quit {
            return !self.quit;
        }
        // A display is ready (`signalled`), or none signalled within the limit (WAIT_TIMEOUT
        // or WAIT_FAILED, and `signalled` is `None`).
        if !first && let Some(overlay) = self.overlay.as_mut() {
            let turn = FrameTurn {
                woke,
                woke_qpc,
                messages,
                handling,
            };
            overlay.on_frame_timed(signalled, turn);
        }
        if let Some(preview) = &self.preview {
            let renderer = self.overlay.as_ref().map(Overlay::renderer);
            if preview.on_frame(signalled, renderer.as_deref()) {
                // Invalidate the failure card before processing its close callback.
                drop(renderer);
                self.defer_failure_card();
            }
        }
        if let Some(toast) = self.toast.as_mut() {
            if toast.on_frame(signalled) {
                log_entrance_frames("toast", toast.entrance_frames());
            }
            if !toast.is_open() {
                self.toast_ended();
            }
        }
        if let Some(menu) = &self.tray_menu {
            menu.on_frame(signalled);
            if !menu.is_open() {
                self.tray_menu = None;
            }
        }
        if let Some((_, menu)) = &self.pin_menu {
            menu.on_frame(signalled);
            if !menu.is_open() {
                self.pin_menu = None;
            }
        }
        for editor in &self.editors {
            editor.on_frame_timed(signalled, woke, woke_qpc);
        }
        self.drain();
        true
    }

    fn toast_ended(&mut self) {
        let failed = self.toast.take().is_some_and(|toast| !toast.presented());
        self.waiting.finish_warning(failed);
    }

    /// Handles every message and event already waiting, without blocking. `false` on
    /// WM_QUIT.
    fn pump(&mut self) -> bool {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            self.dispatch_message(&msg);
            if !is_high_freq_pointer_msg(msg.message) {
                self.drain();
            }
        }
        self.drain();
        true
    }

    /// What shows next of what waits ([`next_show`]). During the overlay's exit fade they
    /// show over it: `transient::Host::place` raises each to the top of the topmost
    /// windows, above the overlay's (raised once, when it opened), without the focus.
    fn next_waiting(&self) -> Option<Show> {
        if self.away() {
            return None;
        }
        let busy = self
            .overlay
            .as_ref()
            .is_some_and(|o| o.is_open() || o.exit_needs_frames());
        // The clipboard may answer before the picture is in ([`ClipFeed`]).
        let held = self.stage.holds_windows() || self.reading.is_some();
        let next = next_show(self.waiting.toast.is_some(), self.waiting.card, held, busy);
        if next.is_some() || busy || held {
            return next;
        }
        self.next_recovery().or_else(|| {
            (self.held.settings_not_saved && self.toast.is_none()).then_some(Show::SettingsNotSaved)
        })
    }

    /// Shows the next window that waits, if it may show now; logs the capture's breakdown
    /// once nothing waits.
    fn show_waiting(&mut self) {
        let at = self.waiting.timing.as_ref().map(|d| ms_since(d.confirmed));
        let started = Instant::now();
        let mut next = self.next_waiting();
        if next.is_some() && self.locked.is_none() {
            self.ask_whether_locked(false);
            next = self.next_waiting();
        }
        if next.is_some()
            && self.overlay.as_ref().is_some_and(Overlay::is_fading)
            && let Some(d) = self.waiting.timing.as_mut()
        {
            d.over_fade = true;
        }
        match next {
            Some(Show::Toast) => {
                let mut staged = false;
                if let Some((area, says)) = self.waiting.toast.take() {
                    match self.take_staged_toast(area, says) {
                        Some(s) => {
                            self.toast = Some(s.show());
                            staged = true;
                        }
                        None => self.show_toast(area, says),
                    }
                }
                if let (Some(d), Some(at)) = (self.waiting.timing.as_mut(), at) {
                    d.toast = self.toast.is_some().then(|| (at, ms_since(started)));
                    d.toast_steps = self.toast.as_ref().map(|t| (t.show_steps(), staged));
                }
                // A Windows notification is only handed to its thread (no window of ours to
                // paint on this turn): it goes now, beside the toast, instead of a turn later,
                // which the toast's animation made a frame's wait (median 5 ms in the logs,
                // up to 28 ms).
                if self.waiting.card && self.uses_notification() {
                    let at = self.waiting.timing.as_ref().map(|d| ms_since(d.confirmed));
                    self.show_waiting_card(at, Instant::now());
                }
            }
            Some(Show::Card) => self.show_waiting_card(at, started),
            Some(Show::NotifyFailure(id)) => self.notify_failure(id),
            Some(Show::Failure(id)) => self.show_failure(id),
            Some(Show::SaveWarning(id, area)) => {
                let line = match self.waiting.recovery.get(id).map(|f| &f.note) {
                    Some(PreviewNote::SaveFailed { kind, .. }) => {
                        crate::editor_window::save_failed_text(*kind)
                    }
                    _ => crate::editor_window::SAVE_FAILED,
                };
                let says = ToastSays::Say(snip_render::ToastKind::Problem, line);
                let shown = self.try_toast(area, says);
                let state = if shown {
                    #[cfg(test)]
                    self.toasts_said.push(line);
                    Warning::Showing
                } else {
                    Warning::Deferred
                };
                if let Some(f) = self.waiting.recovery.get_mut(id) {
                    f.warning = Some(state);
                }
            }
            Some(Show::SettingsNotSaved) => {
                self.held.settings_not_saved = false;
                self.problem_toast(SETTINGS_NOT_SAVED);
            }
            None => self.stage_toast(),
        }
        if self.waiting.toast.is_none()
            && !self.waiting.card
            && !self.stage.holds_windows()
            && let Some(d) = self.waiting.timing.take()
        {
            d.log();
        }
    }

    /// Shows the waiting corner card, or hands over the Windows notification
    /// ([`App::show_card`]), for [`App::show_waiting`]: `at` is when, after the confirm, and
    /// `started` the moment it began, for the capture's timing line.
    fn show_waiting_card(&mut self, at: Option<f64>, started: Instant) {
        self.waiting.card = false;
        let shown = self.show_card();
        if let (Some(d), Some(at)) = (self.waiting.timing.as_mut(), at) {
            d.card = shown.then(|| (at, ms_since(started)));
        }
        self.forget_finished_capture();
    }

    /// While a screenshot's copy runs and the overlay no longer needs the UI thread, makes
    /// its "copied" toast ready to show: painted and presented in its hidden window, with no
    /// window call ([`Toast::stage`]). Window calls would compete with the clipboard thread
    /// for the window manager's lock. Once the clipboard answers, name, place and show
    /// the toast together. Only stage when no toast is visible ([`Toast::show`]).
    /// An unwanted toast (another capture, a failed copy or different text) stays hidden
    /// and goes back to its slot.
    fn stage_toast(&mut self) {
        let capture = self.waiting.timing.as_ref().map(|d| d.capture);
        // Keep the request until the copy answers (the setting may change),
        // but do not paint and present a hidden toast while it is off.
        let wanted = self
            .waiting
            .toast
            .zip(capture)
            .filter(|_| self.settings.screenshots.copied_toast);
        if let Some((id, s)) = &self.waiting.staged
            && wanted.is_none_or(|((area, says), c)| c != *id || !s.is_for(area, says))
        {
            self.waiting.staged = None;
        }
        let Some(((area, says), id)) = wanted else {
            return;
        };
        let busy = self
            .overlay
            .as_ref()
            .is_none_or(|o| o.is_open() || o.exit_needs_frames());
        if self.waiting.staged.is_some()
            || !matches!(
                says,
                ToastSays::Copied
                    | ToastSays::CopiedAndSaved
                    | ToastSays::WindowCopied
                    | ToastSays::WindowCopiedAndSaved
            )
            || busy
            || !self.stage.holds_windows()
            || self.toast.is_some()
        {
            return;
        }
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        if overlay.device().is_err() {
            return;
        }
        match Toast::stage(&overlay.renderer(), &self.toast_slot, area, says) {
            Ok(s) => self.waiting.staged = Some((id, s)),
            Err(e) => warn!("toast: cannot make it ready ahead: {e}"),
        }
    }

    /// The staged toast ([`App::stage_toast`]) if it is the one to show now for `area`
    /// saying `says` and no toast shows; any other staged one goes.
    fn take_staged_toast(&mut self, area: Rect, says: ToastSays) -> Option<StagedToast> {
        let capture = self.waiting.timing.as_ref().map(|d| d.capture);
        let (id, s) = self.waiting.staged.take()?;
        (capture == Some(id) && s.is_for(area, says) && self.toast.is_none()).then_some(s)
    }

    /// Makes the toast's and the card's windows ahead of their first use: made on the spot,
    /// they took long enough to stall the overlay's exit fade. A failure only loses the head
    /// start; showing makes them then.
    fn prepare_transients(&mut self) {
        let Some(overlay) = self.overlay.as_ref() else {
            return;
        };
        let renderer = overlay.renderer();
        let t = Instant::now();
        if let Err(e) = Toast::prepare(&renderer, &self.toast_slot) {
            warn!("toast: cannot prepare its window: {e}");
        }
        let toast_ms = ms_since(t);
        let t = Instant::now();
        if let Err(e) = Preview::prepare(&renderer, &self.card_slot) {
            warn!("preview: cannot prepare its window: {e}");
        }
        info!(toast_ms, card_ms = ms_since(t), "transient windows made");
        if self.settings.screenshots.pins {
            self.pins.prepare_spare(&renderer);
        } else {
            self.pins.defer_spare();
        }
        drop(renderer);
        self.prepare_tray_menu();
    }

    /// Handles every message and event already waiting, without blocking; for tests.
    pub fn run_pending(&mut self) {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local; messages of this thread only.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            self.handle_message(&msg);
        }
        self.drain();
        self.poll_reading(false);
        self.poll_pin_flattens();
        // The settings remembered so far are on disk.
        self.settings_writer.flush();
    }

    /// Hands the keys back, finishes the saves under way and renders the clipboard's delayed
    /// formats. Windows settings stay as they are. Runs once; dropping the App runs it too.
    pub fn shutdown(&mut self) {
        // Give every shortcut back before waiting for a recording or a save.
        self.keys = Keys::default();
        self.mailbox.watch.stop();
        // A recording under way is finished and kept (at most a few seconds' wait).
        self.recorder.finish_for_quit();
        self.sync_display_hold();
        let unsaved = self.unsaved_editors();
        if unsaved > 0 {
            // `snip quit` and the session's end ask first; only a forced end (or a quit
            // without the message loop) gets here with edits unsaved.
            warn!(unsaved, "editor: closed with unsaved changes as Core ends");
        }
        self.editors.clear();
        // Pins do not survive Core.
        self.pin_flattens.clear();
        self.pins.drop_all();
        // A tool chosen in the last moments is not lost.
        if self.tool_due.is_some() || self.frame_memory.dirty {
            self.stop_tool_timer();
            self.write_last_tool();
        }
        // The choices remembered last are on disk before Core ends.
        self.settings_writer.flush();
        self.preview = None;
        self.toast = None;
        // A confirmed file copy may still be reading back before it has a job.
        if self
            .reading
            .as_ref()
            .is_some_and(|r| r.output == CaptureOutput::PngFile)
        {
            self.poll_reading(true);
        }
        self.png_copies.finish();
        self.reading = None;
        self.stage = Stage::Idle;
        self.waiting = Waiting::default();
        // Destroys their windows.
        self.tray_menu = None;
        self.pin_menu = None;
        self.pin_menu_slot.borrow_mut().take();
        self.toast_slot.borrow_mut().take();
        self.card_slot.borrow_mut().take();
        self.tray_menu_slot.borrow_mut().take();
        crate::tray_menu::drop_icons();
        self.drop_warm(DropReason::Unused);
        self.watcher = None;
        self.tray = None;
        // Saves already asked for finish first.
        self.saver = None;
        NOTICE_GATE.set(None);
        self.system.borrow_mut().exit(None);
        SYSTEM.set(None);
        MAILBOX.set(None);
        SETTINGS_FLUSH.set(None);
    }

    /// Only a capture needs watching between messages. A blocked overlay should
    /// clear quickly, unless restarting could discard an editor's work or a pin.
    fn watch_work(&self, mut work: Work) {
        let capture = self.capture_open();
        if work == Work::IDLE && capture {
            work = Work::CAPTURE;
        }
        let protect_editor = if capture {
            self.editors.iter().any(Editor::blocks_update)
        } else {
            !self.editors.is_empty()
        };
        if self.pins.count() != 0 || protect_editor || !self.waiting.recovery.pending.is_empty() {
            work = work.with_picture();
        }
        self.mailbox.watch.working(work);
    }

    fn dispatch_message(&mut self, msg: &MSG) {
        self.watch_work(Work::MESSAGE);
        let ours = msg.hwnd == self.hwnd;
        let wake = ours && msg.message == WM_SNIP_WAKE;
        self.woken |= wake;
        if ours && msg.message == WM_TIMER && msg.wParam.0 == WARM_TIMER {
            self.on_warm_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == LAYOUT_TIMER {
            self.on_layout_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == TOOL_TIMER {
            self.on_tool_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == IDLE_TRIM_TIMER {
            self.on_idle_trim_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == DRIVER_TRIM_TIMER {
            self.on_driver_trim_timer();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == SWEEP_TIMER {
            crate::record_flow::sweep_temporary_soon(&self.data_dir);
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == SESSION_TIMER {
            self.watch_the_session();
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == SAVE_QUESTION_TIMER {
            self.kill_timer(SAVE_QUESTION_TIMER);
            // Even an early tick must end the wait once its only wake is gone.
            if let Some(round) = &mut self.unsaved_round {
                round.save_deadline = Some(Instant::now());
            }
        } else if ours && msg.message == WM_TIMER && msg.wParam.0 == SETTINGS_TIMER {
            self.on_settings_timer();
        } else if !wake {
            // SAFETY: `msg` came from GetMessageW or PeekMessageW on this thread.
            unsafe {
                let _ = TranslateMessage(msg);
                DispatchMessageW(msg);
            }
        }
    }

    fn handle_message(&mut self, msg: &MSG) {
        self.dispatch_message(msg);
        self.drain();
    }

    /// Takes the overlay's result, then every waiting event, then applies settings that
    /// waited for the capture's end, then serves what the editor windows ask for.
    fn drain(&mut self) {
        let draining = crate::turn_watch::wait_begins();
        self.drain_events();
        crate::turn_watch::drain_ends(draining);
    }

    /// [`App::drain`]'s work.
    fn drain_events(&mut self) {
        loop {
            if self.update_quit {
                return;
            }
            if let Some((result, source)) = self.overlay.as_mut().and_then(Overlay::take_delivery) {
                self.watch_work(Work::CAPTURE);
                self.sync_key_routing();
                self.finish_capture(result, source);
                continue;
            }
            self.watch_work(Work::DRAIN);
            match self.events.try_recv() {
                Ok(event) => self.handle_event(event),
                Err(_) => break,
            }
        }
        // After `finish_capture`, so the capture is delivered first: nothing more on its way
        // to the clipboard. Only a check when nothing waits.
        if self.deferred.is_some()
            && !self.capture_in_progress()
            && let Some(settings) = self.deferred.take()
        {
            self.apply(settings);
        }
        self.sync_key_routing();
        self.sync_display_hold();
        self.sync_record_ahead();
        self.serve_editors();
        self.serve_pins();
        self.follow_device();
        self.renew_retired_overlay();
        self.schedule_tool_write();
        self.cool_ui_after_menu();
        self.schedule_idle_trim();
    }

    /// The tray menu that warmed the windows helper has closed: `cool` lets the GPU it took
    /// go (a window opened from the menu keeps it; the helper's vsync thread wakes on every
    /// vblank while it holds the GPU).
    fn cool_ui_after_menu(&mut self) {
        if self.ui_warmed && !self.tray_menu.as_ref().is_some_and(TrayMenuWindow::is_open) {
            self.ui_warmed = false;
            self.open_ui(UiWindow::Cool);
        }
    }

    /// Whether a window that draws with the renderer is open, or a capture or recording is
    /// under way ([`IdleTrim::on_turn`]).
    fn renderer_in_use(&self) -> bool {
        // The overlay covers its lens; `reading`, the stage and `waiting` cover a picture
        // read back from the renderer's device and its copy, before the toast and card show.
        self.delay_pending()
            || self.reading.is_some()
            || !self.pin_flattens.is_empty()
            || self.stage.holds_windows()
            || self.waiting.toast.is_some()
            || self.waiting.card
            || self
                .overlay
                .as_ref()
                .is_some_and(|o| o.is_open() || o.is_fading())
            || !self.editors.is_empty()
            || self.preview.as_ref().is_some_and(Preview::is_open)
            || self.toast.as_ref().is_some_and(Toast::is_open)
            || self.tray_menu.as_ref().is_some_and(TrayMenuWindow::is_open)
            || self.pin_menu.as_ref().is_some_and(|m| m.1.is_open())
            || self.recorder.active()
    }

    /// Sets or kills [`IDLE_TRIM_TIMER`] as [`IdleTrim::on_turn`] says. Only a few fields
    /// are read here, after every message.
    fn schedule_idle_trim(&mut self) {
        let in_use = self.renderer_in_use();
        self.prefix_warm.on_turn(in_use, Instant::now);
        if self.renderer.is_none() {
            return;
        }
        match self.idle_trim.on_turn(graphics_in_use(in_use, &self.warm)) {
            idle_trim::Timer::Set => {
                let set = self.set_timer(IDLE_TRIM_TIMER, idle_trim::DELAY);
                self.idle_trim.timer_set(usize::from(set));
            }
            idle_trim::Timer::Kill => self.kill_timer(IDLE_TRIM_TIMER),
            idle_trim::Timer::Keep => {}
        }
    }

    /// [`IDLE_TRIM_TIMER`] ran out: the renderer gives back what it keeps between drawings
    /// if nothing has drawn since ([`idle_trim`]).
    fn on_idle_trim_timer(&mut self) {
        self.kill_timer(IDLE_TRIM_TIMER);
        let busy = graphics_in_use(self.renderer_in_use(), &self.warm)
            || self.device_retry.waits_for_prefix(&self.warm);
        if !self.idle_trim.on_timer(busy) {
            return;
        }
        self.retry_display_device();
        // A recording can take over the corner card without dismissing the screenshot.
        // By now any click queued for the old card has had a chance to run.
        self.forget_finished_capture();
        self.kept.trim_idle();
        self.spare_pictures = None;
        snip_capture::trim_idle();
        if let Some(overlay) = self.overlay.as_ref() {
            overlay.trim_idle();
        }
        if let Some(renderer) = self.renderer.as_ref() {
            let started = Instant::now();
            renderer.trim_idle(0, true);
            // Workaround for an Intel graphics driver timer-resolution leak (not a driver
            // fix): release any leaked per-process tick request while nothing is active.
            let timer_released = snip_win::release_timer_resolution();
            // The trim releases the resources the prefix paints to warm. This can
            // happen five seconds before the usual quiet period would expire.
            self.prefix_warm = PrefixWarm::default();
            info!(
                ms = ms_since(started),
                private_mb = idle_trim::private_mb(),
                timer_released,
                "renderer: idle memory given back"
            );
            // The driver can still be retiring the resources just unbound.
            // One later trim releases them without a wait on this thread.
            self.set_timer(DRIVER_TRIM_TIMER, idle_trim::DRIVER_DELAY);
        }
    }

    /// Run once after an idle trim, never again until another drawing
    /// and a full idle period. Skip it if a new capture has started.
    fn on_driver_trim_timer(&mut self) {
        self.kill_timer(DRIVER_TRIM_TIMER);
        if self
            .idle_trim
            .still_idle(graphics_in_use(self.renderer_in_use(), &self.warm))
            && let Some(renderer) = self.renderer.as_ref()
        {
            let started = Instant::now();
            renderer.trim_idle(0, true);
            let timer_released = snip_win::release_timer_resolution();
            info!(
                ms = ms_since(started),
                private_mb = idle_trim::private_mb(),
                timer_released,
                "renderer: returned late driver allocations"
            );
        }
    }

    /// The overlay's windows were retired as they hid ([`Overlay::retired`]: left out of
    /// captures for a pointer-free picture, never set back): [`LAYOUT_TIMER`] is set, so
    /// they are made again and warmed off any capture's path, as after a display change.
    fn renew_retired_overlay(&mut self) {
        if self.overlay.as_mut().is_some_and(Overlay::take_retired) {
            self.schedule_layout_warm();
        }
    }

    /// A quiet pin may still be waiting for its PNG to rebuild from.
    fn device_retry_blocked(&self) -> bool {
        self.locked == Some(true)
            || self.pins.count() != 0
            || self.pins.is_covered()
            || graphics_in_use(self.renderer_in_use(), &self.warm)
    }

    /// Wait for the new display layout to settle. If there is a capture,
    /// pin or editor, the ordinary idle trim will try once it ends.
    fn schedule_device_retry(&mut self) {
        if self.device_retry == DeviceRetry::Pending {
            self.idle_trim.mark_used();
            if !self.device_retry_blocked() {
                self.schedule_layout_warm();
            }
        }
    }

    /// Called only from the layout and idle timers.
    fn retry_display_device(&mut self) {
        if self.device_retry != DeviceRetry::Pending {
            return;
        }
        let busy = self.device_retry_blocked();
        if !self.device_retry.take_if_idle(busy) {
            return;
        }
        let Some(renderer) = self.renderer.as_ref() else {
            return;
        };
        self.mailbox.watch.working(Work::DEVICE);
        match renderer.retry_hardware() {
            Ok(true) => {
                self.pins.defer_spare();
                self.pin_menu_slot.borrow_mut().take();
                self.toast_slot.borrow_mut().take();
                self.card_slot.borrow_mut().take();
                self.tray_menu_slot.borrow_mut().take();
                self.follow_device();
                self.prepare_transients();
            }
            Ok(false) => {}
            Err(e) => warn!("display: keeping the software device: {e}"),
        }
    }

    /// After a graphics reset one window saw first (it made the shared renderer's new
    /// device), the others make their swap chains and pictures again: every editor
    /// repaints, and a closed overlay makes its windows again. An open overlay closes as
    /// painting on its lost device fails. Only a number is compared on other turns.
    fn follow_device(&mut self) {
        let Some(renderer) = self.renderer.as_ref() else {
            return;
        };
        let generation = renderer.generation();
        if generation == self.device_generation {
            return;
        }
        self.mailbox.watch.working(Work::DEVICE);
        self.device_generation = generation;
        if self.waiting.recovery.card_open() {
            self.preview = None;
        }
        self.waiting.recovery.interrupt();
        self.waiting.retry_delivery();
        self.spare_pictures = None;
        info!(generation, "graphics device made again: the windows follow");
        // The staging textures and the clean worker's WinRT wrapper can
        // each keep the old device alive without another capture.
        snip_capture::release_replaced_device(&renderer.device());
        // The pins' pictures were on the old device: each is made again from its PNG.
        self.pin_menu = None;
        if self.pins.count() > 0 {
            let (made, closed) = self.pins.rebuild(renderer);
            if !closed.is_empty() {
                warn!(
                    made,
                    closed = closed.len(),
                    "pin: the graphics device was lost; pins without a picture yet closed"
                );
            }
        }
        for e in &self.editors {
            e.follow_device();
        }
        if let Some(o) = self.overlay.as_mut().filter(|o| !o.is_open())
            && let Err(e) = o.device()
        {
            warn!("overlay: cannot follow the new graphics device: {e}");
        }
        self.idle_trim.mark_used();
    }

    /// A tool was chosen since the last look ([`ToolMemory`]): [`TOOL_TIMER`] is set (again)
    /// to write it once the choices stop. Only a cell is read here, after every message.
    fn schedule_tool_write(&mut self) {
        let last = self.tools.last_name();
        let written = self.settings.screenshots.last_tool;
        if self.tool_due == Some(last) || (self.tool_due.is_none() && last == written) {
            return;
        }
        self.tool_due = Some(last);
        self.restart_tool_timer();
    }

    fn restart_tool_timer(&self) {
        // If it fails, the tool is written as Core ends.
        self.set_timer(TOOL_TIMER, TOOL_WRITE_DELAY);
    }

    /// [`TOOL_TIMER`] fired: the tool last chosen is written, unless the overlay is open or
    /// an editor holds a press (then the timer fires again later).
    fn on_tool_timer(&mut self) {
        let busy = self.overlay.as_ref().is_some_and(Overlay::is_open)
            || self.editors.iter().any(Editor::pressed);
        if busy {
            return;
        }
        self.stop_tool_timer();
        self.write_last_tool();
    }

    fn stop_tool_timer(&mut self) {
        self.kill_timer(TOOL_TIMER);
        self.tool_due = None;
    }

    /// Writes the tool last chosen into the settings file (`last_tool`) if it changed.
    fn write_last_tool(&mut self) {
        if let Some(edit) = self.frame_memory.take_edit() {
            // Frame is kept outside Settings. The atomic writer compares the
            // entire parsed table with the requested edit before publishing.
            self.settings_writer.write(edit, |_| true);
            self.settings_write_gen.fetch_add(1, Ordering::AcqRel);
        }
        let last = self.tools.last_name();
        if last == self.settings.screenshots.last_tool {
            return;
        }
        self.remember(|s| s.screenshots.last_tool = last);
        self.tool_said.1 = Some(last);
        let value = format!("\"{}\"", last.as_str());
        self.write_setting("screenshots", "last_tool", value, move |s| {
            s.screenshots.last_tool == last
        });
    }

    /// Opens an editor window on `picture`, saved as `file` if it was, centred on the
    /// monitor of `near` (the corner card's area). Each call opens its own window.
    pub(crate) fn open_editor(
        &mut self,
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        near: Option<Rect>,
    ) -> Result<(), WinError> {
        self.open_editor_while(picture, file, near, EditorSource::Capture, None, &|| true)
    }

    /// File and paste opens have no save target. Their alpha belongs to the artwork.
    pub(crate) fn open_picture_while(
        &mut self,
        (picture, source, name): crate::open_picture::OpenedPicture,
        still_waiting: &dyn Fn() -> bool,
    ) -> Result<(), WinError> {
        self.open_editor_while(picture, None, None, source, name, still_waiting)
    }

    fn open_editor_while(
        &mut self,
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        near: Option<Rect>,
        source: EditorSource,
        imported_name: Option<Arc<str>>,
        still_waiting: &dyn Fn() -> bool,
    ) -> Result<(), WinError> {
        // A decoded paste can be queued behind Quit. Once the unsaved
        // editors have been settled, never acknowledge another editor.
        if self.quit {
            return Err(WinError::new(
                "editor: Core is closing",
                windows::Win32::Foundation::E_ABORT.0,
            ));
        }
        self.mailbox.watch.working(Work::PICTURE);
        let options = EditorOptions {
            show: self.overlay.is_some(),
            frame_style: self.frame_memory.style,
            source,
            auto_copy: self.settings.screenshots.auto_copy_edits,
            near,
            style: None,
            animations: None,
            acrylic: None,
            tools: Some(self.tools.clone()),
            text: self.settings.text.enabled,
            pen_hides: self.settings.text.pen_hides_words,
            renderer: self.renderer.clone(),
            picker_copy_on_click: self.settings.screenshots.picker_copy_on_click,
            picker_copy_format: self.settings.screenshots.picker_copy_format,
            pins: self.settings.screenshots.pins,
        };
        let window = Editor::open_while(picture, file, options, still_waiting)?;
        window.set_imported_name(imported_name);
        window.set_png_copies(Rc::clone(&self.png_copies));
        let unsaved = window.needs_save_on_exit();
        self.editors.push(window);
        if unsaved {
            EndBlock::protect_until_refresh();
        }
        self.spare_pictures = None;
        // An open editor keeps the idle trim away; it reads nothing back through them. Those
        // of later captures stay: the next one is faster with them.
        snip_capture::release_kept_staging();
        Ok(())
    }

    /// Keep a picture counted until its window takes over or the job is dropped,
    /// including while its completion waits in the mailbox.
    fn spawn_picture<T: Send + 'static>(
        &self,
        name: &str,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&mut App, T) + Send + 'static,
    ) -> std::io::Result<()> {
        let mb = self.mailbox.clone();
        let opening = CountedWork::picture();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let picture = work();
                mb.send(Event::Call(Box::new(move |app| {
                    let _opening = opening;
                    then(app, picture);
                })));
            })?;
        Ok(())
    }

    /// The external callback for shell_launch::Action::run. Never send
    /// Explorer's file through the normal, mutable recording path.
    pub(crate) fn external_clip(&mut self, path: PathBuf) -> Result<(), &'static str> {
        if self.quit || self.unsaved_round.as_ref().is_some_and(|round| round.quit) {
            return Err("Facet is closing. Try again in a moment");
        }
        let endings = self.recorder.open_external_clip(&path);
        self.show_endings(endings);
        Ok(())
    }

    /// Handles `facet open <file>` when this launch started Core cold: decodes off the UI
    /// thread and opens the editor (or shows a short problem toast if the file cannot open).
    fn open_picture_command(&mut self, path: PathBuf) {
        let spawned = self.spawn_picture(
            "facet-open-picture",
            move || crate::open_picture::read_picture_file(&path),
            |app, outcome| {
                if let Err(line) = crate::open_picture::finish_cold_open(outcome, |bitmap| {
                    app.open_picture_while(bitmap, &|| true)
                }) {
                    app.problem_toast(line);
                }
            },
        );
        if let Err(e) = spawned {
            warn!("open: cannot start decode thread: {e}");
            self.problem_toast(crate::open_picture::OPEN_BUSY);
        }
    }

    /// Read the editor's decisions before checking Quit or dropping closed windows.
    fn serve_editor_requests(&mut self) {
        let requests: Vec<(usize, EditorRequest)> = self
            .editors
            .iter()
            .enumerate()
            .flat_map(|(i, e)| e.take_requests().into_iter().map(move |r| (i, r)))
            .collect();
        for (i, r) in requests {
            match r {
                EditorRequest::FrameStyle(style) => {
                    if self.frame_memory.choose(style) {
                        self.restart_tool_timer();
                    }
                }
                EditorRequest::CaptureSaving(id) => self.new_attempt(id),
                EditorRequest::CaptureResolved(id, at, path) => self.resolve_capture(id, at, path),
                EditorRequest::Pin => self.pin_from_editor(i),
                EditorRequest::Share | EditorRequest::PollShare => {
                    let allowed = self.accepting_shell();
                    if let Some(editor) = self.editors.get_mut(i) {
                        if let Err(why) = allowed {
                            editor.cancel_share();
                            if r == EditorRequest::Share {
                                editor.share_failed(why);
                            }
                        } else if r == EditorRequest::Share {
                            editor.share_picture(&self.data_dir);
                        } else {
                            editor.poll_share();
                        }
                    }
                }
                EditorRequest::OpenFolder => {
                    let hwnd = self.editors.get(i).map_or(0, Editor::hwnd);
                    // Explorer starts on a thread; its failure comes back to the editor here.
                    let mb = self.mailbox.clone();
                    let failed = move |_| {
                        mb.send(Event::Call(Box::new(move |app: &mut App| {
                            app.editor_folder_failed(hwnd);
                        })));
                    };
                    if self
                        .screenshots_folder()
                        .and_then(|f| open_folder(f, failed))
                        .is_err()
                    {
                        self.editor_folder_failed(hwnd);
                    }
                }
                EditorRequest::OpenSettings => {
                    self.on_command(Command::Window(UiWindow::Settings));
                }
                EditorRequest::PickerCopyOnClick(on) => self.remember_copy_on_click(on),
            }
        }
    }

    fn serve_editors(&mut self) {
        self.serve_editor_requests();
        self.advance_unsaved();
        self.editors.retain(Editor::is_open);
        // A recovery can outlive its editor or have no editor at all.
        // Count a capture just once if the editor also has unsaved edits.
        let recovery = &self.waiting.recovery;
        let unsaved = usize::from(self.capture_writes_pending())
            + recovery.pending.len()
            + self
                .editors
                .iter()
                .filter(|e| {
                    e.needs_save_on_exit()
                        && e.capture_id().and_then(|id| recovery.get(id)).is_none()
                })
                .count();
        UNSAVED_EDITORS.set(unsaved);
        let mut block = END_BLOCK.get();
        if block.retry_until.is_some()
            && (unsaved == 0 && !SAVES.with(|s| s.busy())
                || self.unsaved_stamp() != block.retry_stamp)
        {
            block.retry_until = None;
        }
        if block.settle(unsaved) {
            // SAFETY: Core's own window, on its thread.
            if let Err(e) = unsafe { ShutdownBlockReasonDestroy(self.hwnd) } {
                warn!("session end: cannot take the block's reason back: {e}");
            }
            info!("session end: released the block");
        }
        END_BLOCK.set(block);
    }

    /// The screenshots folder the editor window `hwnd` asked for could not be opened
    /// (the detailed reason can contain a path). Tell the editor if still open.
    fn editor_folder_failed(&self, hwnd: isize) {
        warn!("editor: cannot open the screenshots folder");
        if let Some(editor) = self.editors.iter().find(|e| e.hwnd() == hwnd) {
            editor.folder_failed();
        }
    }

    /// An update must not discard a capture that has not reached a file yet.
    /// Quit asks about changed documents and pastes without a file.
    pub(crate) fn has_unsaved_picture(&self) -> bool {
        self.busy()
            || SAVES.with(|s| s.busy())
            || self.capture_writes_pending()
            || self.stage.holds_windows()
            || !self.waiting.recovery.pending.is_empty()
            || self
                .last
                .as_ref()
                .is_some_and(|c| c.saving || c.saved.is_none())
            || !self.closed.is_empty()
            || !self.pin_flattens.is_empty()
            || self.pins.count() != 0
            || PICTURES.with(|p| p.busy())
            || self.unsaved_round.is_some()
            || self.editors.iter().any(Editor::blocks_update)
    }

    pub(crate) fn video_blocks_update(&mut self) -> bool {
        self.recorder.blocks_update(|| {
            // A headless test has its own data directory even with a live helper.
            #[cfg(test)]
            let dir = Some(self.data_dir.clone().into_os_string());
            #[cfg(not(test))]
            let dir = snip_win::test_var_os!(DATA_DIR_VAR).filter(|d| !d.is_empty());
            let name = snip_ipc::video_instance(dir.as_deref().map(Path::new));
            snip_win::wait_for_instance_free(&name, Duration::ZERO)
        })
    }

    fn unsaved_editors(&self) -> usize {
        self.editors
            .iter()
            .filter(|e| e.needs_save_on_exit())
            .count()
    }

    /// Asks each editor with unsaved work to close, one after the
    /// other, then quits when `quit` and none is left unsaved. A round already under way
    /// goes on (quitting at its end if either asked for it).
    fn ask_unsaved_editors(&mut self, quit: bool) {
        crate::editor_window::KEPT.take();
        match &mut self.unsaved_round {
            Some(round) => round.quit |= quit,
            None => {
                self.unsaved_round = Some(UnsavedRound {
                    quit,
                    asked: Vec::new(),
                    save_deadline: None,
                });
            }
        }
        self.serve_editors();
    }

    /// The round of questions goes on. It ends at once when the user cancels any question, and
    /// when it is for quitting also when any save fails: even a picture without edits may be
    /// nowhere else. Else nothing while an editor asks; when an editor asked is still modified
    /// the round ends there; otherwise the next modified editor asks. Once none is left to
    /// ask, Core quits if the round was for that and no edits are left unsaved. Quitting waits
    /// here for the saves still running, so no answer can change under the questions.
    fn advance_unsaved(&mut self) {
        let Some(mut round) = self.unsaved_round.take() else {
            return;
        };
        self.mailbox.watch.working(Work::PICTURE);
        loop {
            let kept = crate::editor_window::KEPT.get();
            if kept.cancelled || (round.quit && kept.save_failed) {
                info!(quit = round.quit, ?kept, "editors asked: cancelled");
                return;
            }
            // Asking an editor to close can join its writer. Never do that
            // during sign-out while the disk may still be busy.
            if !round.quit && (self.capture_writes_pending() || SAVES.with(|s| s.busy())) {
                self.defer_sign_out(round);
                return;
            }
            if self.editors.iter().any(|e| e.is_open() && e.asking()) {
                self.unsaved_round = Some(round);
                return;
            }
            if round.quit && !self.editors.iter().all(Editor::settle_saves) {
                info!("quit: cancelled, a save failed");
                return;
            }
            // A save just settled or a synchronous answer may have resolved a capture.
            self.serve_editor_requests();
            // One that only waits for its save closes by itself (the session's end).
            let needs_question = |e: &&Editor| !e.is_closing() && e.needs_save_on_exit();
            let kept = self
                .editors
                .iter()
                .filter(needs_question)
                .any(|e| round.asked.contains(&e.hwnd()));
            let next = self
                .editors
                .iter()
                .filter(needs_question)
                .find(|e| !round.asked.contains(&e.hwnd()));
            match next {
                Some(e) if !kept => {
                    if self.away() {
                        self.unsaved_round = Some(round);
                        return;
                    }
                    round.asked.push(e.hwnd());
                    let _ = e.ask_close();
                }
                _ => break,
            }
        }
        let unsaved = self.unsaved_editors();
        info!(unsaved, quit = round.quit, "editors asked");
        if !round.quit && self.waiting.recovery.pending.is_empty() {
            return;
        }
        if unsaved != 0 {
            info!(unsaved, "quit: cancelled, edits are unsaved");
            return;
        }
        // Editor saves were joined above. Shutdown drains independent PNG copies.
        if self.capture_writes_pending()
            || (!self.waiting.recovery.pending.is_empty() && self.away())
        {
            self.unsaved_round = Some(round);
        } else if !self.confirm_loss(if round.quit {
            LossAction::Quit
        } else {
            LossAction::SignOut
        }) {
            self.offer_cards(false);
        } else if round.quit {
            self.finish_quit(false);
        }
    }

    /// After either quit check. No further dialogs or queued work can
    /// separate the update deadline check from the decision.
    pub(crate) fn finish_quit(&mut self, update: bool) {
        self.mailbox.watch.stop();
        self.update_quit = update;
        self.quit = true;
        // All questions are resolved. Cancel never gets here.
        self.keys = Keys::default();
        // SAFETY: plain call; it ends this thread's message loop.
        unsafe { PostQuitMessage(0) };
    }

    /// Has the hook route the overlay's keys to it while an overlay without the focus is
    /// open, and routes Esc only during a recording countdown or a pending game foreground
    /// acquisition.
    fn sync_key_routing(&mut self) {
        // During a recording's countdown or a pending game foreground acquisition, the hook
        // takes Esc only so Esc never reaches the game before ownership arrives.
        let escape_only = self.recorder.counting_down()
            || self
                .overlay
                .as_ref()
                .is_some_and(Overlay::wants_hook_escape);
        let wanted = self
            .overlay
            .as_ref()
            .and_then(Overlay::activation)
            .is_some_and(|a| a == Activation::Unfocused);
        // No hook (paused, or every key left to Windows, with the overlay or countdown
        // started another way): one with no keys of its own routes Esc and the overlay's
        // keys all the same, as the countdown and the overlay promise. It stays until the
        // keys are installed again.
        if (wanted || escape_only) && self.keys.routing.is_none() && self.use_keys {
            info!("keyboard hook: one for routing only");
            self.hook_with(Vec::new());
        }
        // The pin setting can change without reinstalling the hook.
        if wanted && let Some(r) = &self.keys.routing {
            r.set_pins(self.settings.screenshots.pins);
        }
        #[cfg(test)]
        let routing: Option<&dyn RouteKeys> = self
            .routing_probe
            .as_deref()
            .map(|r| r as &dyn RouteKeys)
            .or_else(|| self.keys.routing.as_ref().map(|r| r as &dyn RouteKeys));
        #[cfg(not(test))]
        let routing = self.keys.routing.as_ref().map(|r| r as &dyn RouteKeys);
        if self.routing.sync(routing, wanted, escape_only) {
            warn!("overlay without the focus, but no keyboard hook: no keys");
        }
        // Ctrl+arrows are the overlay's only while its keyboard selection runs (a store of
        // one flag, read by the hook at its next key).
        if let Some(r) = &self.keys.routing {
            r.set_keyboard_selection(
                wanted
                    && self
                        .overlay
                        .as_ref()
                        .is_some_and(Overlay::keyboard_selecting),
            );
        }
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Trigger(t, hooked) => self.on_trigger_from(t, hooked),
            Event::ScreenClip(key, t, seen) => {
                if let Some(slot) = self
                    .last_hook_trigger
                    .iter_mut()
                    .find(|slot| slot.is_none_or(|(last, _)| last == key))
                {
                    *slot = Some((key, seen));
                }
                self.on_trigger_from(t, Some(seen));
            }
            // Esc during the countdown throws the recording away (the hook routes the keys
            // while it runs).
            Event::OverlayKey(key)
                if self.recorder.counting_down()
                    && key.vk == windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0 =>
            {
                info!("record: Esc during the countdown");
                self.recorder.send(snip_ipc::VideoRequest::Discard);
            }
            Event::OverlayKey(key) => {
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.on_hook_key(key);
                }
            }
            Event::OverlayActivationChanged => self.sync_key_routing(),
            Event::Video(e) => self.on_video_event(e),
            Event::Prefix(held) => self.on_prefix(held),
            Event::WindowCopy(seen) => self.on_window_copy(seen),
            Event::InstantCapture(request, seen) => self.on_instant_capture(request, seen),
            Event::ClipboardChanged => self.on_clipboard_changed(),
            // Closed as Esc closes it; `drain` then takes the result, which turns the hook's
            // key routing off, and dropping the session puts the priorities back. Sessions
            // made ahead may be for monitors or a desktop that are gone.
            #[cfg(test)]
            Event::CloseOverlay(reason) if self.ignore_system_closes => {
                info!(?reason, "test: the session's notice is ignored");
            }
            Event::CloseOverlay(reason) => {
                if matches!(
                    reason,
                    CloseReason::DisplayOff
                        | CloseReason::Suspending
                        | CloseReason::SessionDisconnected
                ) {
                    self.waiting.recovery.pause(reason);
                    self.waiting.interrupt_warning();
                }
                if self.waiting.recovery.card_open() {
                    self.preview = Preview::rest(self.take_preview());
                }
                if reason == CloseReason::DisplayOff {
                    self.device_retry = DeviceRetry::DisplayOff;
                }
                if reason == CloseReason::SessionLocked {
                    self.set_locked(true);
                }
                // The user left: the capture would start at a moment nobody chose, over
                // whatever is there after the return. A monitor change alone is no leaving.
                if self.delay_pending()
                    && matches!(
                        reason,
                        CloseReason::SessionLocked
                            | CloseReason::SessionDisconnected
                            | CloseReason::Suspending
                            | CloseReason::DisplayOff
                    )
                {
                    info!(?reason, "delay: cancelled");
                    self.cancel_delay();
                }
                self.drop_warm(DropReason::Changed);
                if let Some(overlay) = self.overlay.as_mut() {
                    overlay.cancel(reason);
                }
                if reason == CloseReason::DisplayChanged {
                    self.schedule_layout_warm();
                }
            }
            Event::StopRecording(why) => self.stop_recording_for(why),
            Event::Back(reason) => {
                self.waiting.recovery.resume(reason);
                self.waiting.retry_delivery();
            }
            Event::DisplayOn => {
                self.waiting.recovery.resume(CloseReason::DisplayOff);
                self.waiting.retry_delivery();
                let software = self
                    .renderer
                    .as_ref()
                    .is_some_and(|r| r.backend() == snip_render::Backend::Software);
                if self.device_retry.display_on(software) {
                    self.schedule_device_retry();
                }
            }
            Event::Unlocked => {
                self.waiting
                    .recovery
                    .resume(CloseReason::SessionDisconnected);
                self.set_locked(false);
            }
            Event::Args(args) => match parse_command(&args) {
                Ok(c) if crate::command::window_may_carry(&c) => self.on_command(c),
                Ok(_) => warn!("command line: only taken over the pipe; dropped"),
                Err(_) => warn!("command line: invalid arguments; dropped"),
            },
            Event::Tray(command) => self.on_tray(command),
            Event::TrayMenu(command) => {
                let can_record =
                    self.settings.recording.enabled && !self.recording() && !self.busy();
                if menu_capture(command, can_record) {
                    self.clear_for_menu_capture();
                }
                self.on_tray(command);
            }
            Event::SettingsLoaded(look) => {
                self.settings_reload_pending = false;
                self.apply_reloaded_settings(look);
            }
            Event::SettingsRechecked(look) => {
                // Not when a good read came while this one was under way.
                if matches!(look.found, SettingsFound::Failed)
                    && self.settings_failing
                    && self.is_newest_look(look.order)
                {
                    self.tell_unreadable();
                }
                self.apply_reloaded_settings(look);
            }
            Event::SettingsRetry => self.reload_settings(),
            // Cancelled when its time was already up.
            Event::DelayOver(_, id) if !self.delay_pending() || id != self.delay_id => {}
            Event::DelayOver(mode, _) => {
                self.cancel_delay();
                self.trigger_at = Some(Instant::now());
                self.hook_ms = None;
                self.capture(Start::Overlay(mode));
            }
            Event::Saved {
                capture,
                outcome,
                _reply,
            } => self.on_saved(capture, outcome),
            Event::PinPngFailed(pin) => self.pin_png_failed(pin),
            Event::Preview {
                capture,
                ticket,
                action,
            } => {
                // A late close from a replaced card is never the user's dismissal.
                match (self.waiting.recovery.get(capture), ticket) {
                    (Some(f), Some(t)) if f.offer == Offer::Card(t) => {
                        self.on_preview(capture, action)
                    }
                    (Some(_), None) if action == PreviewAction::Open => self.open_kept(capture),
                    (None, None) => self.on_preview(capture, action),
                    _ => {}
                }
            }
            Event::ClipCard { id, action } => self.on_clip_card(id, action),
            Event::Notification(args) => self.on_notification(&args),
            Event::NotificationReturned(n) => self.on_notification_returned(n),
            Event::TextDone(done) => {
                if let Some(o) = self.overlay.as_mut() {
                    o.text_done(done);
                }
            }
            Event::AskUnsaved => self.ask_unsaved_editors(false),
            Event::Call(f) => {
                self.watch_work(Work::REQUEST);
                let _ipc_span = info_span!("ipc").entered();
                f(self);
            }
            Event::Copied {
                capture,
                result,
                at,
                steps,
            } => self.on_copied(capture, result, at, steps),
        }
    }

    /// A sender for later launches' command lines (`InstanceGuard::on_args`).
    pub fn command_sender(&self) -> impl Fn(Vec<String>) + Send + 'static {
        let mb = self.mailbox.clone();
        move |args| mb.send(Event::Args(args))
    }

    /// A handle that runs closures on this App from other threads (the pipe's server).
    pub fn handle(&self) -> AppHandle {
        AppHandle {
            mailbox: self.mailbox.clone(),
            reloader: self.settings_reloader(),
        }
    }

    fn settings_reloader(&self) -> SettingsReloader {
        SettingsReloader {
            path: self.settings_path.clone(),
            flusher: self.settings_writer.flusher(),
            write_gen: Arc::clone(&self.settings_write_gen),
            looks: Arc::clone(&self.settings_looks),
        }
    }

    /// Whether the keyboard hook is installed and alive. None is while Core is paused, or
    /// when no binding needs it.
    pub(crate) fn hook_alive(&self) -> bool {
        self.keys
            .hook
            .as_ref()
            .is_some_and(|h| h.lock().unwrap_or_else(PoisonError::into_inner).is_alive())
    }

    /// Where the "Always use this tool for Win+Shift+S" switch stands, against what the
    /// settings ask for: the step it names leads to that state.
    pub(crate) fn always_status(&self) -> AlwaysStatus {
        let wanted = self.settings.shortcuts.always_win_shift_s;
        screenclip::status_toward(self.system.borrow().store.as_ref(), wanted)
    }

    /// Opens the Text extractor's overlay for snip-ui, as a command line's capture opens
    /// the screenshot overlay: also while paused. False, and nothing opens, with text
    /// recognition off (`[text] enabled`).
    pub(crate) fn open_text_extractor(&mut self) -> bool {
        if !self.settings.text.enabled {
            return false;
        }
        self.trigger_at = Some(Instant::now());
        self.hook_ms = None;
        self.capture(Start::TextExtractor);
        true
    }

    fn delay_pending(&self) -> bool {
        self.delay_pending.load(Ordering::Acquire)
    }

    /// A capture is under way: the overlay is open or a delayed capture waits. A command
    /// line's capture works while paused; a key's does not (see `on_trigger`).
    fn busy(&self) -> bool {
        self.delay_pending() || self.capture_open()
    }

    fn capture_open(&self) -> bool {
        self.overlay.as_ref().is_some_and(Overlay::is_open)
    }

    /// The overlay or a recording holds the keys and windows until capture ends.
    /// New settings wait until then ([`App::apply`]).
    fn capture_in_progress(&self) -> bool {
        self.capture_open() || self.recorder.active()
    }

    // ---------- Screen recording ----------

    /// A recording is under way: starting, counting down, recording, paused or finishing.
    pub fn recording(&self) -> bool {
        self.recorder.active()
    }

    /// The recording helper's report of the recording's state (`Request::RecordingState`),
    /// and what shows when it ended.
    pub fn on_recording_state(&mut self, state: snip_ipc::RecState) {
        if let Some(o) = &mut self.overlay {
            match &state {
                snip_ipc::RecState::Countdown { .. } | snip_ipc::RecState::Recording { .. } => {
                    o.release_record_hold();
                }
                snip_ipc::RecState::Failed { .. }
                | snip_ipc::RecState::Discarded
                | snip_ipc::RecState::TooShort => {
                    o.cancel_record_hold();
                }
                _ => {}
            }
        }
        let endings = self.recorder.on_state(state);
        self.sync_display_hold();
        self.show_endings(endings);
        self.sync_key_routing();
    }

    /// Starts recording `selection` with per-start [`RecordOptions`].
    pub(crate) fn start_recording_with(
        &mut self,
        selection: RecordSelection,
        options: RecordOptions,
    ) -> Result<(), RecordRefusal> {
        let started = self.recorder.start(
            &self.settings,
            &self.data_dir,
            &self.session,
            selection,
            options,
        );
        self.sync_display_hold();
        match started {
            // A recording keeps the idle trim away; it reads nothing back through them.
            Ok(()) => {
                self.spare_pictures = None;
                snip_capture::release_kept_staging();
            }
            Err(RecordRefusal::AlreadyRunning) => self.say_already_running(),
            Err(RecordRefusal::NoFolder) => self.show_endings(vec![Ending::Message {
                title: crate::record_flow::STOPPED_TITLE,
                line: crate::record_flow::failed_line(
                    snip_ipc::StopReason::WriteFailed,
                    !self.settings.recording.auto_save,
                ),
            }]),
            Err(RecordRefusal::NoHelper | RecordRefusal::BadJob) => {
                self.show_endings(vec![Ending::Message {
                    title: crate::record_flow::STOPPED_TITLE,
                    line: crate::record_flow::FAILED,
                }])
            }
            Err(RecordRefusal::Off | RecordRefusal::ZoneTooSmall) => {}
        }
        self.sync_key_routing();
        started
    }

    /// A Record asked for by Home, the tray or `facet.exe record`: the overlay on its
    /// Record side. Refused with recording off, and while a recording runs (with the top
    /// toast).
    pub(crate) fn record_request(&mut self, mode: Option<ModeName>) -> Result<(), &'static str> {
        if !self.settings.recording.enabled {
            return Err(RECORDING_OFF);
        }
        if self.recorder.active() {
            self.say_already_running();
            return Err(ALREADY_RUNNING);
        }
        self.trigger_at = Some(Instant::now());
        self.hook_ms = None;
        self.capture(Start::Record(mode.map(mode_from_name)));
        Ok(())
    }

    /// Asks Windows for the lock and unlock notices. While it refuses (its session service
    /// may start after Facet does at a sign-in), [`SESSION_TIMER`] asks again, less and less
    /// often. Whether the session is locked is asked each time, and counts at once: after
    /// registering, so a lock between the two comes as a notice.
    fn watch_the_session(&mut self) {
        self.kill_timer(SESSION_TIMER);
        let came = self.session_notices_come;
        if !came {
            match (self.session_notices)(self.hwnd) {
                Ok(()) => self.session_notices_come = true,
                Err(e) => {
                    warn!("session notices: cannot register ({e}); asked again later");
                    self.session_refused = self.session_refused.saturating_add(1);
                    let wait = snip_win::session_notice_retry(self.session_refused);
                    if !self.set_timer(SESSION_TIMER, wait) {
                        warn!("session notices: cannot set the timer to ask again");
                    }
                }
            }
        }
        // They come from now on: an unlock before had none.
        self.ask_whether_locked(!came && self.session_notices_come);
    }

    /// Asks Windows whether the session is locked. A lock no notice told of yet does what
    /// its notice does. A known lock stays while Windows does not say, unless `forget`.
    fn ask_whether_locked(&mut self, forget: bool) {
        let Some(locked) = (self.session_locked)() else {
            if forget || self.locked != Some(true) {
                self.set_locked(None);
            }
            return;
        };
        if let Some(gate) = self.notifier.as_ref().and_then(|n| n.gate()) {
            gate.heard(locked);
        }
        if locked && self.locked != Some(true) {
            self.mailbox
                .send(Event::CloseOverlay(CloseReason::SessionLocked));
            self.mailbox
                .send(Event::StopRecording(CloseReason::SessionLocked.describe()));
        }
        self.set_locked(locked);
    }

    /// No delayed capture waits any more.
    fn cancel_delay(&mut self) {
        if self.delay_pending.swap(false, Ordering::AcqRel)
            && let Some(routing) = &self.keys.routing
        {
            routing.refresh_window_key();
        }
        self.delay_cancel = None;
    }

    /// The session is locked, or not, or nobody knows any more: once it is not known to be
    /// locked, what came meanwhile shows, once.
    fn set_locked(&mut self, locked: impl Into<Option<bool>>) {
        let locked = locked.into();
        let before = std::mem::replace(&mut self.locked, locked);
        if before == locked {
            return;
        }
        info!(?locked, "session");
        if locked == Some(true) {
            self.waiting.interrupt_warning();
        }
        if locked == Some(true) && self.waiting.recovery.card_open() {
            self.preview = Preview::rest(self.take_preview());
        }
        if before != Some(true) {
            return;
        }
        self.waiting.retry_delivery();
        self.schedule_device_retry();
        if let Some((id, clip, auto_save)) = self.held.clip.take() {
            self.show_clip_notice(id, clip, auto_save);
        }
        if let Some((area, says)) = self.held.toast.take() {
            self.show_toast(area, says);
        }
        if self.held.settings_not_saved
            || self.waiting.card
            || !self.waiting.recovery.pending.is_empty()
        {
            self.show_waiting();
        }
    }

    /// Windows locked, disconnected, put to sleep or turned off the display (`why`): a
    /// recording under way stops as its Stop button stops it, keeping its file; the helper
    /// discards a countdown.
    fn stop_recording_for(&mut self, why: &'static str) {
        if !self.recorder.may_record() {
            return;
        }
        info!(
            why,
            "record: stop, as Windows locked, slept or turned the display off"
        );
        self.recorder.send(snip_ipc::VideoRequest::Stop);
    }

    /// Holds the display on while a recording runs, from its start until it has ended
    /// (kept, discarded, refused or the helper gone): Windows' display timeout never ends
    /// one; the user turning the display off still does ([`Event::StopRecording`]).
    fn sync_display_hold(&mut self) {
        let wanted = self.recorder.active();
        if wanted != self.display_held {
            self.display_held = wanted;
            info!(on = wanted, "display: held on while recording");
            (self.display_hold)(wanted);
        }
    }

    /// The recording helper follows the overlay: started ahead of the job once it shows its
    /// Record side, told to end when it closes without a recording
    /// ([`Recorder::sync_ahead`]).
    fn sync_record_ahead(&mut self) {
        let (open, record_ready) = self.overlay.as_ref().map_or((false, false), |o| {
            (o.is_open(), o.on_record_side() || o.can_record_selection())
        });
        let offered = self.settings.recording.enabled;
        self.recorder.sync_ahead(open, record_ready, offered);
        if open && record_ready && offered {
            let settled = self
                .overlay
                .as_ref()
                .and_then(crate::overlay_window::Overlay::settled_record_selection);
            self.recorder
                .expect(settled.as_ref(), self.settings.recording.fps);
        }
    }

    fn say_already_running(&mut self) {
        info!("record: a recording is already running");
        self.problem_toast(ALREADY_RUNNING);
    }

    /// Where a recording's toast shows: on the recording's monitor, else the primary one.
    fn toast_area(&self) -> Rect {
        self.recorder
            .area()
            .or_else(|| primary_work_area().ok().map(|(r, _)| r))
            .unwrap_or_default()
    }

    fn on_video_event(&mut self, event: VideoEvent) {
        let was_active = self.recorder.active();
        let endings = match event {
            VideoEvent::Exited { child, code } => self.recorder.on_exit(child, code),
            VideoEvent::Launched { child, result } => self.recorder.on_launched(child, result),
            VideoEvent::Reply {
                child,
                start,
                clip,
                reply,
                server,
            } => self.recorder.on_reply(child, start, clip, reply, server),
            VideoEvent::Found { reply, server } => self.recorder.on_found(reply, server),
        };
        if was_active
            && !self.recorder.active()
            && let Some(o) = &mut self.overlay
        {
            o.cancel_record_hold();
        }
        self.sync_display_hold();
        self.show_endings(endings);
        self.sync_key_routing();
    }

    /// Shows what a recording ended with, as `[screenshots]` says ([`preview_wanted`]):
    /// the saved clip's notice when `preview` allows it, a message, or a saved clip's
    /// warning, when `preview_errors` does (a warning not allowed leaves the plain notice to
    /// `preview`), as a Windows notification or the corner card; toasts always. A clip the
    /// helper opened for review (`[recording] after_stop = "review"`) has no notice.
    /// A clip made with auto-save off goes on the clipboard first only when not opened for
    /// review; its notice says so, or, when no notice says it (a warning, the preview off),
    /// a toast does. What comes after such a copy shows once the clipboard has answered,
    /// which this thread does not wait for. Their notice's number is given now, so that it
    /// tells which recording ended last, however long the copy takes.
    fn show_endings(&mut self, endings: Vec<Ending>) {
        if endings.is_empty() {
            return;
        }
        let id = self.next_clip;
        self.next_clip += 1;
        self.show_endings_after(id, None, endings);
    }

    /// [`App::show_endings`], their notice numbered `id`, and the clip `copied` before them
    /// (or not), if it was to be.
    fn show_endings_after(&mut self, id: u64, copied: Option<CopyEnd>, endings: Vec<Ending>) {
        // Until a notice has said it.
        let mut untold = copied.is_some();
        let mut endings = endings.into_iter();
        while let Some(ending) = endings.next() {
            match ending {
                Ending::Copy {
                    path,
                    temporary: true,
                } => {
                    let rest = endings.collect();
                    self.copy_clip(&path, move |app, copy| {
                        info!(?copy, "record: the clip copied (auto-save off)");
                        app.show_endings_after(id, Some(copy), rest);
                    });
                    return;
                }
                Ending::Copy { path, .. } => self.copy_clip(&path, |_, copy| {
                    info!(?copy, "record: saved game clip also copied to clipboard");
                }),
                Ending::Toast {
                    problem,
                    text,
                    quiet_game,
                } => {
                    if !problem
                        && text == crate::record_flow::TOO_SHORT
                        && quiet_game
                        && self.settings.recording.game_hud != snip_settings::GameHudMode::Off
                    {
                        info!("record: too-short toast suppressed (game HUD shows it)");
                        continue;
                    }
                    let kind = if problem {
                        snip_render::ToastKind::Problem
                    } else {
                        snip_render::ToastKind::Note
                    };
                    let area = self.toast_area();
                    self.show_toast(area, ToastSays::Say(kind, text));
                }
                Ending::Saved {
                    path,
                    thumbnail,
                    mut warning,
                    quiet_game,
                } => {
                    // A warning that says the clip was copied no longer does; the toast says
                    // that a copy failed. With a newer copy the notice says where the clip is.
                    let not_copied = match copied {
                        Some(CopyEnd::Failed) => Some(snip_render::ClipWarning::new(
                            crate::record_flow::COPY_FAILED_TITLE,
                            crate::record_flow::COPY_FAILED,
                        )),
                        Some(CopyEnd::Newer) => Some(crate::record_flow::still_here()),
                        Some(CopyEnd::Copied) | None => None,
                    };
                    if let Some(plain) = not_copied {
                        warning = Some(warning.map_or(plain, crate::record_flow::not_copied));
                    }
                    let temporary =
                        copied.is_some() || snip_ipc::is_temporary_clip(&path, &self.data_dir);
                    let screenshots = &self.settings.screenshots;
                    let note = |warning| PreviewNote::ClipSaved { warning, temporary };
                    if let Some(w) = warning
                        && !preview_wanted(&note(warning), screenshots)
                    {
                        info!(
                            title = w.title,
                            "record: warning not shown (preview_errors off)"
                        );
                        warning = None;
                    }
                    // A clip that is neither saved nor copied has no plain notice: the
                    // toast says the copy failed.
                    let plain_but_not_copied =
                        temporary && copied != Some(CopyEnd::Copied) && warning.is_none();
                    if plain_but_not_copied {
                        continue;
                    }
                    if warning.is_none()
                        && (quiet_game
                            || (self.settings.recording.game_mode
                                && (self.full_screen_check)().is_full_screen_game()))
                    {
                        info!("record: notification suppressed for full-screen game");
                        if copied == Some(CopyEnd::Copied)
                            && quiet_game
                            && self.settings.recording.game_hud != snip_settings::GameHudMode::Off
                        {
                            untold = false;
                        }
                        continue;
                    }
                    if !preview_wanted(&note(warning), screenshots) {
                        continue;
                    }
                    self.clips.push_back((id, path.clone()));
                    while self.clips.len() > crate::notify::KEPT {
                        if let Some((gone, _)) = self.clips.pop_front()
                            && let Some(n) = self.notifier.as_mut()
                        {
                            n.withdraw(gone);
                        }
                    }
                    // Auto-save off: the notice says the clip was copied, or that the copy
                    // failed; another warning in its place leaves that to the toast.
                    let told = match (copied, warning) {
                        (Some(CopyEnd::Copied), None) => true,
                        (Some(CopyEnd::Failed), Some(w)) => {
                            w.title == crate::record_flow::COPY_FAILED_TITLE
                        }
                        _ => false,
                    };
                    let saved = ClipNotice::Saved {
                        path,
                        thumbnail,
                        warning,
                    };
                    self.show_clip_notice(id, saved, !temporary);
                    if told {
                        untold = false;
                    }
                }
                Ending::Message { title, line } => {
                    let mut w = snip_render::ClipWarning::new(title, line);
                    if copied.is_some_and(|c| c != CopyEnd::Copied) {
                        w = crate::record_flow::not_copied(w);
                    }
                    let (title, line) = (w.title, w.line);
                    let note = PreviewNote::ClipMessage(w);
                    if !preview_wanted(&note, &self.settings.screenshots) {
                        info!("record: message not shown (preview_errors off)");
                        continue;
                    }
                    self.show_clip_notice(id, ClipNotice::Message { title, line }, true);
                }
            }
        }
        if untold && let Some(copy) = copied {
            self.say_clip_copied(copy);
        }
    }

    /// The toast that says a clip was copied, or could not be.
    fn say_clip_copied(&mut self, copy: CopyEnd) {
        let says = match copy {
            CopyEnd::Copied => {
                ToastSays::Say(snip_render::ToastKind::Done, crate::record_flow::COPIED)
            }
            CopyEnd::Newer => return,
            CopyEnd::Failed => copy_failed_toast(),
        };
        let area = self.toast_area();
        self.show_toast(area, says);
    }

    /// Copies the clip at `path`, and has `then` run here once it is on the clipboard or
    /// could not be put there.
    fn copy_clip(&self, path: &Path, then: impl FnOnce(&mut App, CopyEnd) + Send + 'static) {
        let mb = self.mailbox.clone();
        let done = move |result: Result<(), snip_output::ClipError>| {
            if let Err(e) = &result {
                warn!("record: cannot copy the clip: {e:?}");
            }
            let copy = CopyEnd::from(&result);
            mb.send(Event::Call(Box::new(move |app: &mut App| then(app, copy))));
        };
        (self.copy_file)(path, Box::new(done));
    }

    /// Hands a recording's notice to the notifier, with `[screenshots] notification =
    /// "windows"` ([`App::uses_notification`]); otherwise, or when Windows refuses it, the
    /// corner card shows it.
    /// `auto_save` off says the clip was copied rather than saved.
    fn show_clip_notice(&mut self, id: u64, clip: ClipNotice, auto_save: bool) {
        if self.locked.is_none() {
            self.ask_whether_locked(false);
        }
        if self.locked == Some(true) {
            if self.held.clip.as_ref().is_none_or(|held| held.0 < id) {
                self.held.clip = Some((id, clip, auto_save));
            }
            return;
        }
        if id < self.newest_clip {
            return;
        }
        self.newest_clip = id;
        if !self.uses_notification() {
            self.show_clip_card(id, clip, auto_save);
            return;
        }
        // Windows shows no banner over a full-screen browser or video.
        if (self.full_screen_check)().non_game_app {
            let (kind, title) = clip.toast(auto_save);
            self.show_toast(self.toast_area(), ToastSays::Say(kind, title));
        }
        if let Some(notifier) = self.notifier.as_mut() {
            notifier.show(Notice {
                receipt: None,
                capture: id,
                note: PreviewNote::None,
                auto_save,
                picture: Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 })),
                copied_at: None,
                clip: Some(clip),
            });
        }
    }

    /// Shows one plain notification, so Windows lists Facet in its notification settings
    /// (it lists a program only once it has shown a notification of it): for Settings'
    /// priority notifications button, before it opens Windows' page. Shown whatever the
    /// preview style is; false when this run can't show notifications.
    pub(crate) fn send_first_notification(&mut self) -> bool {
        self.ask_whether_locked(false);
        let unlocked = self.locked == Some(false);
        let notifier = self.notifier.as_mut();
        let Some(notifier) = notifier.filter(|n| unlocked && n.available()) else {
            info!("first notification: notifications are unavailable");
            return false;
        };
        notifier.show(Notice {
            receipt: None,
            capture: FIRST_NOTIFICATION_ID,
            note: PreviewNote::None,
            auto_save: false,
            picture: Arc::new(Bitmap::new(snip_geometry::Size { w: 1, h: 1 })),
            copied_at: None,
            clip: Some(ClipNotice::Message {
                title: FIRST_NOTIFICATION_TITLE,
                line: FIRST_NOTIFICATION_LINE,
            }),
        });
        info!("first notification: handed to Windows");
        true
    }

    /// Shows a recording's notice on the corner card, in its recording layout with the card's motion and `preview_seconds`. One card shows at a time: a
    /// capture's card showing goes.
    fn show_clip_card(&mut self, id: u64, clip: ClipNotice, auto_save: bool) {
        let (note, thumbnail) = match clip {
            ClipNotice::Saved {
                thumbnail, warning, ..
            } => (
                PreviewNote::ClipSaved {
                    warning,
                    temporary: !auto_save,
                },
                thumbnail,
            ),
            ClipNotice::Message { title, line } => (
                PreviewNote::ClipMessage(snip_render::ClipWarning::new(title, line)),
                None,
            ),
        };
        // A card still showing gives its place to this one ([`Preview::show_clip`]).
        let old = self.take_preview();
        if let Some(last) = self.last.as_mut() {
            last.preview_open = false;
        }
        self.clip_card = Some((id, note.clone()));
        let Some(overlay) = self.overlay.as_mut() else {
            info!(id, "record: no windows in this run; the card is not shown");
            return;
        };
        if let Err(e) = overlay.device() {
            warn!("record: the renderer is lost; no card: {e}");
            self.clip_card = None;
            return;
        }
        let mb = self.mailbox.clone();
        let shown = Preview::show_clip(
            &overlay.renderer(),
            &self.card_slot,
            note,
            thumbnail,
            auto_save,
            self.settings.screenshots.preview_seconds,
            move |action| mb.send(Event::ClipCard { id, action }),
            old,
        );
        match shown {
            Ok(p) => self.preview = Some(p),
            Err(e) => {
                warn!("record: cannot show the card: {e}");
                self.clip_card = None;
            }
        }
    }

    /// The recording's corner card showing now (or asked for, in a run without windows):
    /// its clip number and what it says; for tests.
    pub fn clip_card(&self) -> Option<(u64, PreviewNote)> {
        self.clip_card.clone()
    }

    /// Share keeps a recording's corner card open. Other actions end it (reported through the
    /// mailbox; tests call it): Open plays the clip, Folder shows it in Explorer, Copy puts
    /// its file on the clipboard, as the notification's buttons do.
    pub fn on_clip_card(&mut self, id: u64, action: PreviewAction) {
        if action == PreviewAction::Share {
            self.begin_card_share(id, true);
            return;
        }
        if self
            .clip_card
            .as_ref()
            .is_some_and(|(shown, _)| *shown == id)
        {
            self.clip_card = None;
            // A click: the card plays its leave and lets its window go by itself.
            if !self.preview.as_ref().is_some_and(Preview::is_open) {
                self.preview = None;
            }
        }
        let click = match action {
            PreviewAction::Open => Click::Clip,
            PreviewAction::Folder => Click::Folder,
            PreviewAction::Copy => Click::CopyFile,
            PreviewAction::Dismissed | PreviewAction::SaveElsewhere | PreviewAction::Share => {
                return;
            }
        };
        self.on_clip_click(id, click);
    }

    /// A click on a recording's notification or card: the clip in the player, in Explorer,
    /// or on the clipboard. Only a clip this run kept, inside the recordings folder, is acted on.
    fn on_clip_click(&mut self, id: u64, click: Click) {
        let Some(path) = self
            .clips
            .iter()
            .find(|(i, _)| *i == id)
            .map(|(_, p)| p.clone())
        else {
            info!(
                id,
                "notification: that clip is no longer kept; nothing opens"
            );
            return;
        };
        // Even a metadata check can wait for an unreachable share. A late answer
        // must not reopen a forgotten clip or overwrite a more recent copy.
        let temporary = snip_ipc::is_temporary_clip(&path, &self.data_dir);
        let folder = self.settings.recording.folder.clone();
        let sequence = (click == Click::CopyFile && self.overlay.is_some())
            .then(snip_output::clipboard_number);
        let mb = self.mailbox.clone();
        let started = std::thread::Builder::new()
            .name("snip-clip-check".into())
            .spawn(move || {
                let allowed = temporary
                    || snip_win::recordings_path(&folder)
                        .is_ok_and(|root| snip_ipc::clip_path_allowed(&path, &root));
                let exists = allowed && path.is_file();
                mb.send(Event::Call(Box::new(move |app| {
                    if !app.clips.iter().any(|(i, p)| *i == id && *p == path) {
                        return;
                    }
                    if !allowed || (!temporary && folder != app.settings.recording.folder) {
                        warn!(id, "notification: the clip is not in the recordings folder");
                        app.clip_problem(crate::record_flow::CLIP_ELSEWHERE);
                    } else if !exists {
                        info!(id, "notification: the clip is no longer there");
                        app.clip_problem(crate::record_flow::CLIP_GONE);
                    } else if sequence.is_none_or(|n| n == snip_output::clipboard_number()) {
                        app.act_on_clip(id, click, &path);
                    }
                })));
            });
        if let Err(e) = started {
            warn!("notification: cannot check the clip: {e}");
            self.clip_problem(crate::record_flow::CANNOT_OPEN);
        }
    }

    fn clip_problem(&mut self, text: &'static str) {
        self.show_endings(vec![Ending::Toast {
            problem: true,
            text,
            quiet_game: false,
        }]);
    }

    fn act_on_clip(&mut self, id: u64, click: Click, path: &Path) {
        info!(id, ?click, "notification: a recording's button");
        match click {
            Click::Clip | Click::Open => {
                let endings = self.recorder.open_clip(path);
                self.show_endings(endings);
            }
            Click::Folder => (self.reveal)(path),
            Click::CopyFile => self.copy_clip(path, App::say_clip_copied),
            Click::SaveElsewhere => {}
        }
    }

    // ---------- Capture ----------

    fn capture(&mut self, start: Start) {
        // Any trigger uses the sessions made ahead, if there are any: they were made for
        // Win+Shift+S, but PrtScn or a command line may come while they exist. A capture
        // that stops early drops them.
        if let Some(warm) = self.warm.take() {
            self.kill_timer(WARM_TIMER);
            self.capture_now(start, warm);
            self.release_prefix();
        } else {
            self.capture_now(start, None);
        }
    }

    fn capture_now(&mut self, start: Start, warm: Option<WarmDuplication>) {
        self.watch_work(Work::CAPTURE);
        let warm_check = self.warm_fs_check.take();
        if self.busy() {
            let action = match start {
                Start::Overlay(_) => Trigger::Screenshot,
                Start::Instant(request) => request.trigger(),
                Start::Record(_) => Trigger::Record,
                Start::TextExtractor => Trigger::TextExtractor,
                Start::ColorPicker => Trigger::ColorPicker,
            };
            self.ignored_trigger(
                action,
                if self.delay_pending() {
                    "delayed"
                } else {
                    "busy"
                },
            );
            return;
        }
        self.captures_started += 1;
        let capture_id = self.captures_started;
        let _capture_span = info_span!("capture", id = capture_id).entered();
        if self.overlay.is_none() {
            info!("capture: no windows in this run");
            return;
        }
        // A recent prefix check on the same window saves another desktop
        // and full-screen query. Its age includes making the warm sessions.
        let reused_check = warm.as_ref().and(warm_check).and_then(|check| {
            check.reuse(Instant::now(), || {
                // SAFETY: plain Win32 query returning the current foreground HWND.
                unsafe { GetForegroundWindow() }.0 as isize
            })
        });
        if reused_check.is_none() && !snip_win::desktop_is_interactive() {
            info!("capture: the desktop is not the user's (lock screen?); nothing happens");
            return;
        }
        // The last overlay may still be fading out: it goes first, so neither the game check
        // nor the freeze sees it.
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.end_exit();
        }
        // Read before the freeze, while the game is still the foreground window. Plain
        // PrtScn opens no overlay, so it needs no look.
        let check = if matches!(
            start,
            Start::Overlay(_) | Start::TextExtractor | Start::ColorPicker | Start::Record(_)
        ) {
            Some(reused_check.unwrap_or_else(self.full_screen_check))
        } else {
            None
        };
        // The toast would sit over the capture bar, which takes the same place: it leaves
        // over the overlay as that shows (below). Plain PrtScn opens no overlay
        // ([`instant_region`]): the toast stays, left out of the capture, and the new one
        // takes its place ([`App::show_toast`]). An open tray menu goes at once.
        self.tray_menu = None;
        self.pin_menu = None;
        self.waiting.toast = None;
        if let Some((game_hwnd, monitor)) = instant_game_record_target(
            start,
            check.as_ref(),
            self.recorder.active(),
            self.settings.recording.enabled,
            self.settings.recording.game_mode,
        ) {
            let monitors = snip_win::monitors()
                .map(|l| l.monitors().iter().map(|m| m.bounds).collect::<Vec<_>>())
                .ok()
                .filter(|ms| ms.contains(&monitor))
                .unwrap_or_else(|| vec![monitor]);
            // Start quiet recording only if the game still owns the foreground.
            // A missing foreground window, another app or Facet itself cancels it.
            let live_fg = self.overlay.as_ref().map_or(0, Overlay::current_foreground);
            let game_is_ours = self
                .overlay
                .as_ref()
                .is_some_and(|o| o.owns_app_window(game_hwnd));
            if live_fg != game_hwnd || game_is_ours {
                info!(
                    foreground_changed = live_fg != game_hwnd,
                    game_is_ours,
                    "capture: game no longer owns foreground at quiet-recording commit; cancelling"
                );
                return;
            }
            self.waiting.interrupt_warning();
            self.toast = None;
            info!("capture: full-screen game in front; starting quiet recording at once");
            let options = RecordOptions {
                from_start_bar: false,
                bar_reveal_delay_ms: 0,
                countdown_override: Some(false),
                quiet_game: true,
            };
            if let Err(why) = self.start_recording_with(
                RecordSelection::Zone {
                    zone: monitor,
                    monitors,
                },
                options,
            ) {
                info!(?why, "record: instant game recording not started");
            }
            return;
        }
        // The windows as they are now, for Rectangle mode's zones: the zones' worker lists
        // them during the freeze (one send here). A menu, a flyout or a tooltip is in the
        // frozen picture but closes as the overlay takes the foreground, and a list made
        // after the first frame has lost it. Not for an instant game recording (above),
        // which opens no overlay.
        if lists_windows_ahead(
            start,
            self.remembered.map(|(mode, _)| mode),
            mode_from_name(self.settings.screenshots.mode),
            self.settings.screenshots.rectangle_zones,
        ) && let Some(overlay) = &self.overlay
        {
            overlay.zone_windows_ahead();
        }
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        let freeze_started = Instant::now();
        let warm_sessions = warm.as_ref().map_or(0, WarmDuplication::len);
        let freeze_options = FreezeOptions {
            defer_clean: should_defer_clean(check.as_ref()),
            pointer: screenshot_pointer(start, &self.settings.screenshots),
        };
        // Once the overlay, toast and menus close, paint while new duplication sessions wait
        // for the compositor's first frame (about 5.5 ms). Over a game, wait for the
        // final key, when duplication would open anyway. On 2026-12-11 this cut median
        // shown_ms from 8.28/8.73 ms to 7.39/7.79 ms after 20 s idle.
        let overlap =
            warm.is_none() && check.is_some() && self.prefix_warm.on_prefix(Instant::now());
        let (mode, quick_markup) =
            capture_choices(start, self.remembered, &self.settings.screenshots);
        let mut cold_warm_ms = None;
        let warm = if overlap {
            let made = snip_win::monitors()
                .ok()
                .zip(overlay.device().ok())
                .map(|(layout, device)| WarmDuplication::make(&device, &layout))
                .filter(|w| !w.is_empty());
            if made.is_some() {
                cold_warm_ms = overlay
                    .prefix_warm(mode, quick_markup)
                    .map_err(|why| debug!(why, "warm-up: first frame not painted at the freeze"))
                    .ok();
            }
            made
        } else {
            warm
        };
        let cold_sessions = if overlap {
            warm.as_ref().map_or(0, WarmDuplication::len)
        } else {
            0
        };
        // The last fade has ended above. Even a capture without a keyboard
        // prefix can use the previous frame's storage now, never its pixels.
        let warm = match self.spare_pictures.take() {
            Some(spare) => Some(spare.attach(warm)),
            None => warm,
        };
        let (mut frozen, window_frame) = if let Start::Instant(InstantRequest {
            window: Some(hwnd),
            ..
        }) = start
        {
            let mut warm = warm;
            let result = freeze_window(hwnd, self.active_window_frame, |frame| {
                let mut frozen =
                    freeze_now(overlay, &mut self.freeze, warm.take(), freeze_options)?;
                if let Some(region) = instant_region(start, frozen.layout(), Some(frame)) {
                    settle_instant(&mut frozen, region);
                }
                Ok((frozen, Some(frame)))
            });
            match result {
                Ok(Some(pair)) => pair,
                failure => {
                    warn!(error = ?failure.err(), "capture: active window lost or unstable");
                    let area = primary_work_area().map(|(r, _)| r).unwrap_or_default();
                    self.show_toast(
                        area,
                        ToastSays::Say(
                            snip_render::ToastKind::Problem,
                            crate::window_copy::WINDOW_CAPTURE_FAILED,
                        ),
                    );
                    return;
                }
            }
        } else {
            match freeze_now(overlay, &mut self.freeze, warm, freeze_options) {
                Ok(f) => (f, None),
                Err(e) => {
                    error!("capture: cannot freeze the screen: {e}");
                    overlay.drop_zone_windows_ahead();
                    return;
                }
            }
        };
        // A session over a full-screen game is bound to the checked game HWND across the
        // freeze: if the user switched to a confirmed foreign application during the freeze,
        // cancel cleanly before touching pins/toasts or showing the overlay. On ordinary
        // desktop opens (`is_full_screen_app() == false`), this branch does zero extra work.
        if let Some(game_hwnd) = check
            .as_ref()
            .and_then(FullScreenCheck::verified_full_screen_app)
        {
            let after_fg = overlay.current_foreground();
            if after_fg != 0 && after_fg != game_hwnd && !overlay.owns_app_window(after_fg) {
                info!(
                    "capture: foreground switched to a foreign app during freeze; cancelling before show"
                );
                overlay.drop_zone_windows_ahead();
                return;
            }
        }
        let frozen_ms = self.trigger_at.map(|t| t.elapsed().as_secs_f64() * 1000.0);
        // Before the trigger reached the UI thread: from the hook's callback (none for a
        // hotkey or a command line).
        let hook_ms = self.hook_ms;
        // The freeze itself, and what came before it since the trigger (the checks).
        let freeze_ms = ms_since(freeze_started);
        let before_freeze_ms = self
            .trigger_at
            .map(|t| snip_capture::ms(freeze_started.saturating_duration_since(t)));
        let activation = check
            .as_ref()
            .map_or(Activation::Focused, overlay_activation);
        // What the game check read, for the log lines below.
        let (quns, covers_monitor, pointer_hidden, pointer_clipped, non_game_app) = match check {
            Some(c) => (
                c.state.to_string(),
                c.covers_monitor,
                c.pointer_hidden,
                c.pointer_clipped,
                c.non_game_app,
            ),
            None => (String::new(), false, false, false, false),
        };
        if let Start::Instant(request) = start
            && let Some(region) = instant_region(start, frozen.layout(), window_frame)
        {
            match request.window {
                Some(_) => info!(
                    hook_ms,
                    frozen_ms,
                    before_freeze_ms,
                    freeze_ms,
                    warm_sessions,
                    "capture: Alt+PrtScn; the active window at once"
                ),
                None => info!(
                    hook_ms,
                    frozen_ms,
                    before_freeze_ms,
                    freeze_ms,
                    warm_sessions,
                    "capture: PrtScn; the whole screen at once"
                ),
            }
            // A window settled before its frame was checked again.
            if window_frame.is_none() {
                settle_instant(&mut frozen, region);
            }
            log_freeze_notes(&frozen);
            self.instant_delivery = Some(request);
            self.deliver(
                Region::Rect(region),
                None,
                CaptureOutput::Image,
                CaptureSource {
                    parts: None,
                    frozen,
                    read: None,
                    attempt: Some(capture_id),
                },
                true,
                false,
            );
            return;
        } else if matches!(start, Start::Instant(_)) {
            warn!("capture: active window lies outside all screens");
            self.show_toast(
                frozen.layout().virtual_bounds(),
                ToastSays::Say(
                    snip_render::ToastKind::Problem,
                    crate::window_copy::WINDOW_CAPTURE_FAILED,
                ),
            );
            return;
        }
        // Shown with Desktop Duplication's picture while the pointer-free one is fetched.
        let clean_pending = frozen.clean_pending();
        // Logged once the overlay shows, not before.
        let notes = frozen.notes();
        let s = &self.settings.screenshots;
        let t = &self.settings.text;
        overlay.set_picker_options(s.picker_copy_on_click, s.picker_copy_format);
        overlay.set_selection_magnifier(s.selection_magnifier);
        overlay.set_unified_overlay(s.unified_overlay);
        overlay.set_magnifier_slow_pointer(s.magnifier_slow_pointer);
        overlay.set_magnifier_hint_shown(s.magnifier_hint_shown);
        overlay.set_magnetic_edges(s.magnetic_edges);
        overlay.set_rectangle_zones(s.rectangle_zones);
        overlay.set_zones_light(s.zones_light);
        overlay.set_pins(s.pins);
        overlay.set_zones_hint_shown(s.zones_hint_shown);
        overlay.set_text(t.enabled, self.mailbox.text_sink());
        overlay.set_pen_hides(t.pen_hides_words);
        let options = ExtractorOptions {
            auto_copy: t.extractor_auto_copy,
            remove_line_breaks: t.extractor_remove_line_breaks,
        };
        overlay.set_extractor_options(options);
        // Paused, none of them opens anything.
        overlay.set_tool_keys(if self.paused {
            ToolKeys::default()
        } else {
            let keys = self.settings.shortcuts.menu_keys();
            ToolKeys {
                text_extractor: keys.text,
                color_picker: keys.color_picker,
            }
        });
        overlay.set_tool_memory(&self.tools);
        overlay.set_full_screen_app(overlay_quiet_game_recording(
            check.as_ref(),
            self.settings.recording.game_mode,
        ));
        overlay.set_full_screen_game(overlay_full_screen_game(check.as_ref()));
        overlay.set_full_screen_open_check(check.as_ref().map(|c| {
            if let Some(hwnd) = c.verified_full_screen_app() {
                (hwnd, true)
            } else {
                (c.verified_foreground().unwrap_or(0), false)
            }
        }));
        overlay.set_zone_game(zone_game_window(check.as_ref(), activation));
        offer_video(overlay, &self.settings, start);
        // Windows the show would make again (a new monitor layout or device) are made now, so
        // the pins, the toast and the card are lent to the windows that show.
        let lends = self.pins.count() > 0
            || self.toast.is_some()
            || self.preview.as_ref().is_some_and(Preview::is_open);
        if lends && let Err(e) = overlay.ready_windows(frozen.layout()) {
            warn!("capture: the overlay's windows are not made ahead: {e}");
        }
        // The frozen picture leaves the pins' chromes out: lent to the overlay's windows, they
        // stay above them as they show, then fade out instead of vanishing.
        if self.pins.count() > 0 {
            self.pins.cover(&overlay.windows_for(frozen.layout()));
        }
        // So are the toast and the corner card: lent the same way, they leave there (the
        // toast over 83 ms as the capture bar takes its place, the card over 167 ms), the
        // card for good, so a cancelled capture does not bring it back.
        if self.toast.is_some() || self.preview.as_ref().is_some_and(Preview::is_open) {
            let started = Instant::now();
            let owners = overlay.windows_for(frozen.layout());
            self.waiting.interrupt_warning();
            let toast = self.toast.as_mut().map(|t| t.cover(&owners)).is_some();
            // cover ends the window like a close click, but the user did not
            // dismiss a failed save. Invalidate this turn before its callback.
            self.waiting.recovery.interrupt();
            let card = self.preview.as_ref().map(|p| p.cover(&owners)).is_some();
            info!(
                toast,
                card,
                lent = !owners.is_empty(),
                cover_us = started.elapsed().as_micros() as u64,
                "capture: the toast and the card leave over the overlay"
            );
        }
        let trigger = self.trigger_at.unwrap_or_else(Instant::now);
        let window_progress = (mode == Mode::Window
            && !matches!(start, Start::TextExtractor | Start::ColorPicker))
        .then(WindowProgress::default);
        overlay.zone_attempt(capture_id, trigger, window_progress.clone());
        let shown = if start == Start::TextExtractor {
            overlay.show_extractor_checked(frozen, options, activation)
        } else if start == Start::ColorPicker {
            overlay.show_picker_checked(frozen, activation)
        } else if let Some(progress) = window_progress {
            // Frameless popups show with their own bounds; what they show is looked at off
            // the open's path, and narrows them when it comes.
            let (windows, hug) = progress.list();
            let shown = overlay.show_with_checked(frozen, windows, mode, quick_markup, activation);
            if shown.is_ok()
                && let Some(hug) = hug
            {
                overlay.hug_later(hug);
            }
            shown
        } else {
            overlay.show_with_lazy_windows(frozen, mode, quick_markup, activation)
        };
        if self.pins.is_covered() && !(shown.is_ok() && overlay.is_open()) {
            self.pins.uncover();
        }
        if let Err(e) = shown {
            error!("capture: cannot show the overlay: {e}");
            overlay.drop_zone_windows_ahead();
            return;
        }
        let deferred = overlay.note_deferred(self.trigger_at);
        self.sync_key_routing();
        if let (Some(t), Some(frozen_ms)) = (self.trigger_at, frozen_ms) {
            info!(
                hook_ms,
                frozen_ms,
                shown_ms = t.elapsed().as_secs_f64() * 1000.0,
                before_freeze_ms,
                freeze_ms,
                warm_sessions,
                cold_sessions,
                cold_warm_ms,
                quns = quns.as_str(),
                covers_monitor,
                pointer_hidden,
                pointer_clipped,
                non_game_app,
                ?activation,
                clean_pending,
                text_extractor = start == Start::TextExtractor,
                color_picker = start == Start::ColorPicker,
                deferred,
                "capture: overlay {}",
                if deferred { "prepared" } else { "shown" }
            );
        }
        for (index, note) in notes.iter().enumerate() {
            log_freeze_timing(index, note.timing);
        }
        // After the open and its log: the chromes the overlay holds fade out over it.
        if self.pins.is_covered() {
            self.pins.fade_covered();
        }
        // And Facet's notification banners still on screen leave it: Windows shows them
        // above the overlay, where they would cover what is to be picked. Only now, once
        // the picture is frozen: a banner up at the hotkey is in it, under the overlay like
        // the rest of the screen, and can be captured. After the first frame, so the call to
        // Windows on the notifier's thread never competes with the open.
        if let Some(notifier) = self.notifier.as_mut() {
            notifier.hide_banners("overlay");
        }
    }

    fn finish_capture(&mut self, result: OverlayResult, source: CaptureSource) {
        let choices = self.overlay.as_ref().and_then(Overlay::last_choices);
        let choices = choices.map(|(mode, quick)| (crate::command::name_from_mode(mode), quick));
        let copy_on_click = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_copy_on_click_change);
        let extractor = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_extractor_change);
        let record_sound = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_record_sound_change);
        let magnifier_hint = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_magnifier_hint_change);
        let zones_hint = self
            .overlay
            .as_mut()
            .and_then(Overlay::take_zones_hint_change);
        let skip_hidden_scan = self
            .overlay
            .as_ref()
            .is_some_and(Overlay::hidden_scan_was_clear);

        // A copy hands the foreground back when the clipboard answers.
        let delivered_now = !matches!(
            result,
            OverlayResult::Copy(..)
                | OverlayResult::ColorCopied { .. }
                | OverlayResult::TextCopied { .. }
        );
        match result {
            OverlayResult::Cancelled => self.keep_pictures(source.frozen.into_pictures()),
            OverlayResult::Record(selection) => {
                // Before the recording's job is made from the settings.
                if let Some(sound) = record_sound {
                    self.remember_record_sound(sound);
                }
                let (from_start_bar, bar_reveal_delay_ms, quiet_game, countdown_override) =
                    self.overlay.as_mut().map_or((true, 0, false, None), |o| {
                        (
                            o.take_record_from_start_bar(),
                            o.take_record_bar_reveal_delay_ms(),
                            o.take_record_quiet_game(),
                            o.take_record_countdown_override(),
                        )
                    });
                let options = RecordOptions {
                    from_start_bar,
                    bar_reveal_delay_ms,
                    countdown_override,
                    quiet_game,
                };
                if let Err(why) = self.start_recording_with(selection, options) {
                    if let Some(o) = &mut self.overlay {
                        o.cancel_record_hold();
                    }
                    info!(?why, "record: not started");
                }
                self.persist_overlay_choices(
                    choices,
                    copy_on_click,
                    extractor,
                    None,
                    magnifier_hint,
                    zones_hint,
                );
                return;
            }
            OverlayResult::Copy(region, drawing) => {
                let closed = self.overlay.as_mut().is_some_and(Overlay::take_closed_copy);
                if closed {
                    // An earlier capture's own end is not this one's.
                    self.poll_reading(true);
                    let area = region.bounds();
                    self.closed
                        .push(ClosedCapture::new(self.next_capture, area));
                }
                self.deliver(
                    region,
                    drawing,
                    CaptureOutput::Image,
                    source,
                    true,
                    skip_hidden_scan,
                );
                // The GPU may still be busy or have failed. Never wait for it to start fading.
                if let Some(o) = &mut self.overlay {
                    o.finish_copy_exit();
                }
            }
            OverlayResult::CopyPngFile(region, drawing) => {
                self.deliver(
                    region,
                    drawing,
                    CaptureOutput::PngFile,
                    source,
                    true,
                    skip_hidden_scan,
                );
            }
            OverlayResult::SaveAs(region, drawing) => {
                self.deliver(
                    region,
                    drawing,
                    CaptureOutput::SaveAs,
                    source,
                    true,
                    skip_hidden_scan,
                );
            }
            OverlayResult::Pin(region, drawing) => {
                self.pin_capture(region, drawing, source, skip_hidden_scan);
            }
            OverlayResult::ColorCopied { colour, at } => {
                self.copy_value(colour.value(), at, ToastSays::ColourCopied(colour));
                self.keep_pictures(source.frozen.into_pictures());
            }
            OverlayResult::TextCopied { text, at } => {
                self.copy_value(text, at, ToastSays::TextCopied);
                self.keep_pictures(source.frozen.into_pictures());
            }
        }
        // A result without a clipboard reply (for example a pin) is delivered now.
        if delivered_now && let Some(o) = &mut self.overlay {
            o.hand_back_now();
        }
        // The choices go to the settings file's writer thread, never in the way of the read
        // back.
        self.persist_overlay_choices(
            choices,
            copy_on_click,
            extractor,
            record_sound,
            magnifier_hint,
            zones_hint,
        );
    }

    fn persist_overlay_choices(
        &mut self,
        choices: Option<(ModeName, bool)>,
        copy_on_click: Option<bool>,
        extractor: Option<ExtractorOptions>,
        record_sound: Option<AudioChanges>,
        magnifier_hint: Option<u8>,
        zones_hint: Option<u8>,
    ) {
        if let Some((area, quick_markup)) = choices {
            self.remembered = Some((mode_from_name(area), quick_markup));
            self.write_choices(area, quick_markup);
        }
        if let Some(on) = copy_on_click {
            self.remember_copy_on_click(on);
        }
        if let Some(options) = extractor {
            self.remember_extractor(options);
        }
        if let Some(sound) = record_sound {
            self.remember_record_sound(sound);
        }
        if let Some(times) = magnifier_hint {
            self.remember_magnifier_hint(times);
        }
        if let Some(times) = zones_hint {
            self.remember_zones_hint(times);
        }
    }

    /// Writes the overlay's mode and Quick markup switch into the settings file (`mode`,
    /// `quick_markup`) when they changed, so they outlast a restart, as Snipping Tool's do.
    fn write_choices(&mut self, area: ModeName, quick_markup: bool) {
        let (mode_changed, quick_changed) =
            changed_choices(&self.settings.screenshots, area, quick_markup);
        if mode_changed {
            self.remember(|s| s.screenshots.mode = area);
            let value = format!("\"{}\"", area.as_str());
            self.write_setting("screenshots", "mode", value, move |s| {
                s.screenshots.mode == area
            });
        }
        if quick_changed {
            remember_setting!(self, screenshots.quick_markup, quick_markup);
        }
    }

    fn remember_copy_on_click(&mut self, on: bool) {
        remember_setting!(self, screenshots.picker_copy_on_click, on, {
            let format = self.settings.screenshots.picker_copy_format;
            for e in &self.editors {
                e.set_picker_options(on, format);
            }
        });
    }

    /// The Text extractor's switches changed on its bar: each one that did is remembered in
    /// the settings file's `[text]` (`extractor_auto_copy`, `extractor_remove_line_breaks`),
    /// as [`App::remember_copy_on_click`] writes its own.
    fn remember_extractor(&mut self, options: ExtractorOptions) {
        if self.settings.text.extractor_auto_copy != options.auto_copy {
            remember_setting!(self, text.extractor_auto_copy, options.auto_copy);
        }
        if self.settings.text.extractor_remove_line_breaks != options.remove_line_breaks {
            remember_setting!(
                self,
                text.extractor_remove_line_breaks,
                options.remove_line_breaks
            );
        }
    }

    /// Both Settings and the Start bar send only their explicit choices here.
    /// Write even a repeated value to repair a wrong key or retry a refused save.
    pub(crate) fn remember_record_sound(&mut self, audio: AudioChanges) {
        let now = crate::vblank_guard::qpc_now();
        let newer = |choice: &AudioChoice, last| choice.at > last && choice.at <= now;
        if let Some(click) = audio
            .system_sound
            .filter(|c| newer(c, self.system_sound_at))
        {
            self.system_sound_at = click.at;
            remember_setting!(self, recording.system_sound, click.value);
        }
        if let Some(click) = audio.microphone.filter(|c| newer(c, self.microphone_at)) {
            self.microphone_at = click.at;
            remember_setting!(self, recording.microphone, click.value);
        }
    }

    fn remember_magnifier_hint(&mut self, times: u8) {
        if self.settings.screenshots.magnifier_hint_shown != times {
            remember_setting!(self, screenshots.magnifier_hint_shown, times);
        }
    }

    fn remember_zones_hint(&mut self, times: u8) {
        if self.settings.screenshots.zones_hint_shown != times {
            remember_setting!(self, screenshots.zones_hint_shown, times);
        }
    }

    fn remember_pin_hint(&mut self, times: u8) {
        if self.settings.screenshots.pin_hint_shown != times {
            remember_setting!(self, screenshots.pin_hint_shown, times);
        }
    }

    /// Makes `set`, a choice Core remembers itself (the overlay's mode, the last tool...), in
    /// the settings in use, and in the settings that wait for the capture's end, which were
    /// read before the choice: the file gets it too ([`App::write_setting`]).
    fn remember(&mut self, set: impl Fn(&mut Settings)) {
        set(&mut self.settings);
        if let Some(waiting) = self.deferred.as_mut() {
            set(waiting);
        }
    }

    /// Writes `key = value` into the settings file's `[section]`, that one line, so the
    /// user's other lines and comments stay; only if the file then reads back with `ok`.
    /// The shared atomic writer does it on the settings writer's thread: this returns at
    /// once (a failure is logged there); a reload or Core's end waits for it.
    fn write_setting(
        &self,
        section: &'static str,
        key: &'static str,
        value: impl Into<String>,
        ok: impl Fn(&Settings) -> bool + Send + 'static,
    ) {
        let edit = snip_settings::Edit::Set {
            section,
            key,
            value: value.into(),
        };
        self.settings_writer.write(edit, ok);
        self.settings_write_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// A colour's value or the extractor's text goes to the clipboard. The
    /// answer wakes Core as for a picture. No sound, card, save or text in logs.
    fn copy_value(&self, text: String, at: Rect, says: ToastSays) {
        let notice = TextNotice {
            capture: self.captures_started,
            at,
            success: self.settings.screenshots.copied_toast.then_some(says),
        };
        let mb = self.mailbox.clone();
        snip_output::clipboard::copy_text_then(text, move |result| {
            match (says, result) {
                (ToastSays::ColourCopied(_), Ok(())) => {
                    info!("colour picker: the value is on the clipboard")
                }
                (ToastSays::ColourCopied(_), Err(e)) => {
                    warn!("colour picker: cannot copy the value: {e}")
                }
                (_, Ok(())) => info!("text extractor: the text is on the clipboard"),
                (_, Err(e)) => warn!("text extractor: cannot copy the text: {e}"),
            }
            mb.send(Event::Call(Box::new(move |app: &mut App| {
                if notice.finish(app.captures_started, result.is_ok(), &mut app.waiting)
                    && let Some(o) = &mut app.overlay
                {
                    o.hand_back_now();
                }
            })));
        });
    }

    /// Starts delivery of `region` from the frozen screen. The overlay may already have
    /// queued the readback before its exit fade. The graphics card copies the selection
    /// back while the UI thread goes on (an overlay's exit fade keeps its frames); a later
    /// turn takes the picture ([`App::poll_reading`], [`App::on_read`]), hands it to the
    /// clipboard's thread and saves it, and the clipboard's answer ([`App::on_copied`]) lets
    /// the sound, the toast and, when `corner_card`, the preview follow. `save_as` opens the
    /// Save as dialog; otherwise `auto_save` decides. Quick markup's `drawing`, if any, is
    /// painted in on the graphics card first and read back with it ([`flatten_frozen`]), or,
    /// if that fails, into the picture once it is back ([`flatten`]); without one, the
    /// picture goes out as it was read.
    fn deliver(
        &mut self,
        region: Region,
        drawing: Option<Document>,
        output: CaptureOutput,
        CaptureSource {
            mut frozen,
            parts,
            read,
            attempt,
        }: CaptureSource,
        corner_card: bool,
        skip_hidden_scan: bool,
    ) {
        let confirmed = Instant::now();
        let save_as = output == CaptureOutput::SaveAs;
        // Taken first: a return below must not leave them set for the next capture.
        let pin = self.pin_delivery.take();
        let (instant, ticket) = match self.instant_delivery.take() {
            Some(request) => (Some(request.kind()), request.ticket),
            None => (None, snip_output::ClipTicket::now()),
        };
        // A fast confirmation can beat the worker. Wait only where the
        // pointer-free pixels can still change this screenshot.
        if frozen.clean_pending() {
            let settled = frozen.settle_for_output(region.bounds());
            for (index, note) in frozen.notes().iter().enumerate() {
                let clean = note.clean;
                if settled.contains(&note.monitor) {
                    info!(
                        monitor = index,
                        method = ?note.method,
                        clean_ms = clean.ms(),
                        replaced = clean.ms().is_some(),
                        waited_ms = ms_since(confirmed),
                        "capture: confirmed before the pointer-free picture; waited for it"
                    );
                }
            }
        }
        if frozen.pointer_draw_failed() {
            warn!("capture: could not draw the frozen pointer, kept the monitor's first picture");
        }
        // An earlier capture still on the graphics card goes out first (two captures within
        // a frame or two).
        self.poll_reading(true);
        // The last capture's breakdown, if its windows never showed.
        if let Some(d) = self.waiting.timing.take() {
            d.log();
        }
        // With a drawing, it is painted in on the graphics card and read back once; if that
        // fails, the picture is read back and the drawing painted in after (`with_drawing`,
        // which decides what goes out when that fails too).
        let flattened = match (&drawing, &self.overlay) {
            (Some(doc), Some(overlay)) => {
                let started = Instant::now();
                let objects = doc.objects().count();
                match start_flatten_frozen(&overlay.renderer(), &frozen, doc, &region) {
                    Ok(work) => Some((work, objects, started)),
                    Err(e) => {
                        warn!("capture: cannot paint the drawing in on the graphics card: {e}");
                        None
                    }
                }
            }
            _ => None,
        };
        let (mut coming, drawing) = match flattened {
            Some((work, objects, started)) => (
                Coming::Flattened {
                    work,
                    objects,
                    started,
                },
                None,
            ),
            None => {
                let read = match read {
                    // The one asked for as the overlay closed failed: the frozen picture is
                    // still here, so it is asked for once more.
                    Some(Err(e)) => {
                        warn!("capture: cannot read the selection back, trying again: {e}");
                        start_read(&frozen, &region)
                    }
                    Some(read) => read,
                    None => start_read(&frozen, &region),
                };
                match read {
                    Ok(r) => (Coming::Read(r), drawing),
                    Err(e) => {
                        error!("capture: cannot read the selection back: {e}");
                        let id = self.next_capture;
                        self.next_capture += 1;
                        self.unread(id, region.bounds(), save_as, pin);
                        return;
                    }
                }
            }
        };
        // The GPU copies above precede any subsequent freeze on this
        // device. A pin owns its own display lifetime, so leave it out.
        if pin.is_none() {
            self.keep_pictures(frozen.into_pictures());
        } else {
            drop(frozen);
        }
        // A plain selection on its way to the clipboard: the clipboard's block is written
        // straight from the read back, ahead of the picture. A freeform's block is cut to its
        // shape there as its picture is (transparent outside), so the clipboard gets the bytes
        // a copy of the finished picture would place.
        // A small one is copied on this thread at once, with nothing to wake or tap.
        let clip = match &mut coming {
            Coming::Read(rb)
                if rb.off_thread()
                    && drawing.is_none()
                    && pin.is_none()
                    && output != CaptureOutput::PngFile =>
            {
                let slot = Arc::new(Mutex::new(None));
                rb.tap(Box::new(ClipTap {
                    block: None,
                    slot: Arc::clone(&slot),
                    wake: self.mailbox.waker(),
                }));
                Some(ClipFeed {
                    slot,
                    handed: None,
                    answer: None,
                })
            }
            _ => None,
        };
        // The loop sleeps while the copy thread copies, until it is done (`App::run`).
        if let Coming::Read(rb) = &mut coming
            && rb.off_thread()
        {
            rb.wake_with(self.mailbox.waker());
        }
        let id = self.next_capture;
        self.next_capture += 1;
        info!(
            run = run_token(),
            attempt,
            capture = id,
            save_as,
            pinned = pin.is_some(),
            "capture delivery"
        );
        self.stage = Stage::Reading(id);
        self.waiting.picture_attempt = attempt;
        self.waiting.timing = Some(Delivery {
            capture: id,
            confirmed,
            read_ms: None,
            copy_ms: None,
            toast: None,
            toast_steps: None,
            card: None,
            over_fade: false,
        });
        EndBlock::protect_until_refresh();
        self.reading = Some(Reading {
            parts,
            id,
            coming,
            bounds: region.bounds(),
            drawing: drawing.map(|d| (d, region)),
            output,
            corner_card,
            skip_hidden_scan,
            started: confirmed,
            pin,
            instant,
            ticket,
            clip,
        });
        // With the graphics card idle (PrtScn, no overlay) the copy may be done already.
        self.poll_reading(false);
    }

    /// Takes the picture being read back once the graphics card has copied it, without
    /// waiting; with `wait`, or past [`READ_LIMIT`], waits for it.
    fn poll_reading(&mut self, wait: bool) {
        self.feed_clipboard();
        let Some(r) = self.reading.as_mut() else {
            return;
        };
        let result: Result<Option<Picture>, String> = match &mut r.coming {
            Coming::Flattened {
                work,
                objects,
                started,
            } => {
                let block = wait || r.started.elapsed() >= READ_LIMIT;
                let taken = if block { work.wait() } else { work.poll() };
                match taken {
                    Ok(Some(bitmap)) => {
                        info!(
                            objects = *objects,
                            ms = ms_since(*started),
                            "capture: drawing flattened"
                        );
                        let all_black = snip_capture::is_all_black(&bitmap);
                        Ok(Some(Picture { bitmap, all_black }))
                    }
                    Ok(None) => Ok(None),
                    Err(e) => Err(e.to_string()),
                }
            }
            Coming::Read(rb) if wait || r.started.elapsed() >= READ_LIMIT => {
                rb.wait().map(Some).map_err(|e| e.to_string())
            }
            Coming::Read(rb) => rb.poll().map_err(|e| e.to_string()),
        };
        #[cfg(test)]
        let result = if self.fail_read {
            Err("failed for the test".to_owned())
        } else {
            result
        };
        match result {
            Ok(None) => {}
            Ok(Some(picture)) => {
                // Written with the picture, on this turn: it still goes first.
                self.feed_clipboard();
                if let Some(r) = self.reading.take() {
                    self.on_read(r, picture);
                }
            }
            Err(e) => {
                error!("capture: cannot read the selection back: {e}");
                let Some(r) = self.reading.take() else {
                    return;
                };
                let handed = r.clip.as_ref().is_some_and(|f| f.handed.is_some());
                self.stage = self.stage.read_failed(handed);
                if handed {
                    // Hand-off does not imply placement. Only the owner's reply
                    // can report success, even if it arrives after this failure.
                    error!("capture: no PNG or save after readback failure");
                    self.unread_handed(&r);
                } else {
                    self.unread(r.id, r.bounds, r.output == CaptureOutput::SaveAs, r.pin);
                }
                self.waiting.timing = None;
            }
        }
    }

    /// Hands the clipboard's block of the capture being read back to the clipboard, once the
    /// copy has written it ([`ClipFeed`]); the picture for its PNG follows in `on_read`.
    fn feed_clipboard(&mut self) {
        let Some(r) = self.reading.as_mut() else {
            return;
        };
        let Some(feed) = r.clip.as_mut().filter(|f| f.handed.is_none()) else {
            return;
        };
        let Some(block) = feed
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let (id, ticket) = (r.id, r.ticket);
        let (picture, later) = snip_output::picture_channel();
        let png = (self.copy_image)(
            CaptureImage::Dib(block, later),
            ticket,
            CopyReply {
                capture: id,
                mailbox: self.mailbox.clone(),
            },
        );
        let due = Rc::new(RefCell::new(Some(picture)));
        DUE_PICTURE.set(Rc::downgrade(&due));
        feed.handed = Some((due, png));
        self.stage = self.stage.read(id);
        if let Some(d) = self.waiting.timing.as_mut().filter(|d| d.capture == id) {
            d.read_ms = Some(ms_since(d.confirmed));
        }
    }

    /// `bitmap`, read back for `region` (whose bounds are `bounds`), with Quick markup's
    /// drawing painted in and cut to the region. If that fails the device is recovered and
    /// the painting tried once more, and if that fails too nothing goes out
    /// ([`drawing_outcome`]).
    fn with_drawing(
        &mut self,
        bitmap: Bitmap,
        doc: &Document,
        region: &Region,
        bounds: Rect,
    ) -> DrawingOutcome {
        let origin = Point {
            x: bounds.left,
            y: bounds.top,
        };
        let started = Instant::now();
        let no_renderer = || {
            WinError::new(
                "capture: no renderer for the drawing",
                windows::Win32::Foundation::E_FAIL.0,
            )
        };
        let mut result = match &self.overlay {
            Some(overlay) => flatten(&overlay.renderer(), &bitmap, doc, origin, region),
            None => Err(no_renderer()),
        };
        if let Err(e) = &result
            && let Some(overlay) = self.overlay.as_mut()
        {
            warn!("capture: cannot paint the drawing into the picture, trying again: {e}");
            result = overlay
                .device()
                .and_then(|_| flatten(&overlay.renderer(), &bitmap, doc, origin, region));
        }
        match &result {
            Ok(_) => info!(
                objects = doc.objects().count(),
                ms = ms_since(started),
                "capture: drawing flattened"
            ),
            Err(e) => error!(
                "capture: cannot paint the drawing into the picture; nothing is copied or \
                 saved: {e}"
            ),
        }
        drawing_outcome(result, bitmap)
    }

    /// Capture `r` had a drawing that could not be painted in: nothing reaches the
    /// clipboard or a file. It ends as a failed copy does (no sound, no toast, the card's "Couldn't copy that image."), the card showing the picture with
    /// what the drawing hid covered.
    fn withhold(&mut self, r: &Reading, plain: Bitmap, error: WinError, black: bool) {
        let id = r.id;
        let card = match &r.drawing {
            Some((doc, _)) => masked(
                plain,
                doc,
                Point {
                    x: r.bounds.left,
                    y: r.bounds.top,
                },
            ),
            None => plain,
        };
        if let Some(d) = self.waiting.timing.as_mut().filter(|d| d.capture == id) {
            d.read_ms = Some(ms_since(d.confirmed));
        }
        self.stage = self.stage.read(id);
        self.waiting.toast = None;
        // A card still leaving over the overlay plays its leave to the end.
        self.preview = Preview::rest(self.take_preview());
        self.replace_last(LastCapture::new(
            id,
            Arc::new(card),
            black,
            false,
            r.corner_card,
        ));
        self.show_preview();
        self.on_copied(
            id,
            Err(snip_output::ClipError::Win(error)),
            Instant::now(),
            Default::default(),
        );
        if r.output == CaptureOutput::PngFile {
            self.waiting.toast = Some((r.bounds, copy_failed_toast()));
        }
        self.forget_finished_capture();
    }

    /// Delivers the finished picture. For a clipboard copy, the toast and corner card
    /// wait for the clipboard's answer while the file can be saved independently.
    fn on_read(&mut self, mut r: Reading, picture: Picture) {
        let Picture {
            bitmap,
            all_black: black,
        } = picture;
        let bitmap = match &r.drawing {
            Some((doc, region)) => match self.with_drawing(bitmap, doc, region, r.bounds) {
                DrawingOutcome::Deliver(b) => b,
                DrawingOutcome::Withhold { plain, error } => {
                    self.withhold(&r, plain, error, black);
                    if let Some(pin) = r.pin {
                        self.pin_png_failed(pin);
                    }
                    return;
                }
            },
            None => bitmap,
        };
        if let Some(d) = self.waiting.timing.as_mut().filter(|d| d.capture == r.id) {
            // Set already when the clipboard's block went first.
            d.read_ms.get_or_insert_with(|| ms_since(d.confirmed));
        }
        if let Some(pin) = r.pin {
            self.on_pin_read(&r, pin, bitmap);
            return;
        }
        if black && !r.corner_card {
            warn!("capture: the picture is all black (protected content?)");
        }
        let id = r.id;
        let bitmap = Arc::new(bitmap);
        self.stage = self.stage.read(id);
        let handed = r.clip.as_mut().and_then(|f| f.handed.take());
        let answered = r.clip.as_ref().and_then(|f| f.answer);
        let clip_png = match handed {
            // The clipboard has its block already: the picture is for its PNG.
            Some((due, png)) => {
                if let Some(picture) = due.borrow_mut().take() {
                    picture.send(Arc::clone(&bitmap));
                }
                png
            }
            None if r.output == CaptureOutput::PngFile => {
                let mailbox = self.mailbox.clone();
                let area = r.bounds;
                self.png_copies.copy(
                    Arc::clone(&bitmap),
                    r.ticket,
                    Box::new(move |result| {
                        let at = Instant::now();
                        mailbox.send(Event::Call(Box::new(move |app| {
                            let failed = matches!(CopyEnd::from(&result), CopyEnd::Failed)
                                && app.stage == Stage::Copying(id);
                            app.on_copied(id, result, at, Default::default());
                            if failed {
                                app.waiting.toast = Some((area, copy_failed_toast()));
                            }
                        })));
                    }),
                );
                Default::default()
            }
            None => (self.copy_image)(
                CaptureImage::Bitmap(Arc::clone(&bitmap)),
                r.ticket,
                CopyReply {
                    capture: id,
                    mailbox: self.mailbox.clone(),
                },
            ),
        };
        // The clipboard thread can work during the exit. Start the fade before any file
        // or window queries, which may take much longer.
        let copied_before_exit = self.overlay.as_mut().is_some_and(Overlay::finish_copy_exit);
        // Where an auto-save goes, known before the toast says whether it saves.
        let plan = file_plan(
            r.output == CaptureOutput::SaveAs,
            self.settings.screenshots.auto_save,
            || self.screenshots_folder(),
        );
        let auto_save = matches!(plan, FilePlan::AutoInto(_) | FilePlan::Cannot(_));
        // The toast shows once the copy has answered, over the overlay's exit fade if it
        // still runs (`show_waiting`); `on_copied` drops it if it is not wanted.
        let toast = capture_toast(r.instant, r.output, matches!(plan, FilePlan::AutoInto(_)));
        self.waiting.toast = Some((r.bounds, toast));
        // The reply can already be in the queue after the exit work. Prepare the hidden
        // toast before draining it, as show_waiting does while a later reply is on its way.
        if copied_before_exit {
            self.stage_toast();
        }
        // After an overlay the old card goes (one still leaving over it plays its leave to
        // the end); PrtScn's and Alt+PrtScn's leave it for the new card to take its place
        // ([`App::show_card`]): a click on it meanwhile is for the old capture, which
        // `on_preview` ignores.
        if r.instant.is_none() {
            self.preview = Preview::rest(self.take_preview());
        }
        let format = self.settings.screenshots.format;
        let mut last = LastCapture::new(id, Arc::clone(&bitmap), black, auto_save, r.corner_card);
        last.parts = r.parts.clone();
        last.warning_area = Some(r.bounds);
        // A saved PNG file stands for the kept capture: the clipboard's PNG (4 to 10 MB at
        // 4K) is held only when no such file is coming.
        let png_file = matches!(plan, FilePlan::AutoInto(_)) && format == ImageFormat::Png;
        if self.notifier.is_some() && !png_file {
            last.clip_png = Some(clip_png);
        }
        // The clipboard answered before the picture was in: as `on_copied` does then.
        if let Some((copy, at)) = answered {
            last.copy = copy;
            last.copied_at = Some(at);
            if !toast_wanted(copy, &self.settings.screenshots) {
                self.waiting.toast = None;
            }
        }
        self.replace_last(last);
        let ask_where = matches!(plan, FilePlan::AskWhere);
        match plan {
            FilePlan::Nothing | FilePlan::AskWhere => {}
            FilePlan::AutoInto(folder) => {
                let name = file_name(Kind::Screenshot, local_now(), extension(format));
                self.queue_save(id, SaveTarget::Auto { folder, name }, format);
            }
            FilePlan::Cannot(reason) => {
                warn!("capture: not saved, no destination");
                if let Some(last) = &mut self.last {
                    last.save_failed = Some((SaveFailure::FolderMissing, reason));
                }
            }
        }
        // Once the copy and any auto-save are under way, so neither waits for window enumeration.
        // Skip when the overlay's background monitor scan already confirmed no capture-hiding
        // windows on the desktop.
        if !r.skip_hidden_scan
            && let Some(last) = self.last.as_mut().filter(|l| l.id == id)
        {
            last.hidden = hidden_from_capture(r.bounds);
        }
        if ask_where {
            let suggested = file_name(Kind::Screenshot, local_now(), extension(format));
            if let Some((path, format)) = self.choose_save_path(&suggested) {
                self.queue_save(id, SaveTarget::Exact(Replacement::checked(path)), format);
            }
        }
        self.show_preview();
        if answered.is_some() && self.closed.iter().any(|c| c.id == id) {
            self.waiting.toast = self.closed_done(id);
        }
        self.forget_finished_capture();
    }

    /// The clipboard's thread placed the picture of `capture` at `at`, or could not: the
    /// sound plays, and the toast and the card may show.
    fn on_copied(
        &mut self,
        capture: u64,
        result: Result<(), snip_output::ClipError>,
        at: Instant,
        steps: snip_output::PlaceSteps,
    ) {
        let copy = CopyEnd::from(&result);
        let stale = !self.waiting.answer_picture(
            &mut self.stage,
            capture,
            copy == CopyEnd::Copied,
            self.overlay.as_ref().and_then(Overlay::fading_attempt),
            || {
                if let Some(o) = &mut self.overlay {
                    o.hand_back_now();
                }
            },
        );
        let size = self
            .last
            .as_ref()
            .filter(|l| l.id == capture)
            .map(|l| l.bitmap.size)
            .or_else(|| {
                self.reading
                    .as_ref()
                    .filter(|r| r.id == capture)
                    .map(|r| r.bounds.size())
            });
        let timing = self
            .waiting
            .timing
            .as_mut()
            .filter(|d| !stale && d.capture == capture);
        // From the confirmation to the bitmap placed, on the clipboard's thread.
        let on_clipboard_ms = timing
            .as_ref()
            .map(|d| at.saturating_duration_since(d.confirmed).as_secs_f64() * 1000.0);
        if let Some(d) = timing {
            d.copy_ms = on_clipboard_ms.zip(d.read_ms).map(|(all, read)| all - read);
        }
        if let Err(e) = result {
            let (stage, code) = match e {
                snip_output::ClipError::Busy => ("open", None),
                snip_output::ClipError::Newer => ("newer copy", None),
                snip_output::ClipError::Unknown => ("no answer in time", None),
                snip_output::ClipError::Win(error) => (error.context, Some(error.code)),
            };
            warn!(
                capture,
                stale,
                stage,
                code,
                ms = on_clipboard_ms,
                open_retries = steps.open_retries,
                dib_placed = steps.dib_placed,
                "capture: not copied"
            );
        } else {
            info!(
                capture,
                stale,
                ms = on_clipboard_ms,
                w = size.map(|s| s.w),
                h = size.map(|s| s.h),
                wait_ms = steps.wait_ms,
                dib_placed = steps.dib_placed,
                started_owner = steps.started_owner,
                open_ms = steps.open_ms,
                open_retries = steps.open_retries,
                empty_ms = steps.empty_ms,
                other_owner = steps.other_owner,
                set_ms = steps.set_ms,
                close_ms = steps.close_ms,
                png_ms = steps.png_ms,
                "capture: on the clipboard"
            );
        }
        let closed = self.closed.iter_mut().find(|c| c.id == capture);
        let closed = closed.map(|c| c.copy = Some(copy)).is_some();
        if stale {
            if let Some((area, says)) = self.closed_done(capture) {
                self.show_toast(area, says);
            }
            return;
        }
        self.waiting.retry_delivery();
        if sound_wanted(copy, &self.settings.screenshots) {
            crate::sound::play_capture_sound();
        }
        if closed {
            // Said whatever `copied_toast` is: the user did not press Copy.
            self.waiting.toast = self.closed_done(capture);
        } else if !toast_wanted(copy, &self.settings.screenshots) {
            self.waiting.toast = None;
        }
        if let Some(last) = self.last.as_mut().filter(|l| l.id == capture) {
            last.copy = copy;
            last.copied_at = Some(at);
        } else if let Some(feed) = self
            .reading
            .as_mut()
            .filter(|r| r.id == capture)
            .and_then(|r| r.clip.as_mut())
        {
            // Its block went ahead of the picture, which is not in yet (`on_read` takes it).
            feed.answer = Some((copy, at));
        }
    }

    /// What `capture` says, if it was finished because its overlay was closed and what
    /// became of it is known now; once. Its picture may still be on its way, and with it its
    /// save.
    fn closed_done(&mut self, capture: u64) -> Option<(Rect, ToastSays)> {
        if self.reading.as_ref().is_some_and(|r| r.id == capture) {
            return None;
        }
        let i = self.closed.iter().position(|c| c.id == capture)?;
        let c = self.closed.get(i).filter(|c| !c.saving)?;
        let copy = c.copy?;
        let says = match c.unread {
            Some(to_save) => unread_says(copy, to_save),
            None => closed_says(copy, c.saved),
        };
        let area = c.area;
        // A copy-only close message must not replace the only warning that
        // this write failed. The warning can wait through a lock or another toast.
        let warning = self
            .waiting
            .recovery
            .get(capture)
            .is_some_and(|f| f.warning.is_some());
        let says = says.filter(|_| !(warning && copy == CopyEnd::Copied));
        self.closed.remove(i);
        // As for every capture, its "copied" shows only with `copied_toast` on.
        says.filter(|s| *s != ToastSays::Copied || self.settings.screenshots.copied_toast)
            .map(|says| (area, says))
    }

    /// The picture of `capture` cannot be read, so it is neither copied nor saved: said on the
    /// monitor of `area`, whatever `copied_toast` is. A pin shows its picture already: only
    /// its automatic save is missed.
    fn unread(&mut self, capture: u64, area: Rect, save_as: bool, pin: Option<PinId>) {
        if let Some(pin) = pin {
            self.pin_png_failed(pin);
        }
        if let Some(i) = self.closed.iter().position(|c| c.id == capture) {
            let area = self.closed.remove(i).area;
            if let Some(says) = closed_says(CopyEnd::Failed, false) {
                self.show_toast(area, says);
            }
        } else if !(save_as || pin.is_some()) {
            self.waiting.toast = Some((area, copy_failed_toast()));
        } else if save_as || self.settings.screenshots.auto_save {
            self.waiting.toast = unread_says(CopyEnd::Copied, true).map(|says| (area, says));
        }
    }

    /// The picture of `r` cannot be read, but the clipboard was given its block: its answer
    /// tells what became of it ([`App::closed_done`]), now if it came already.
    fn unread_handed(&mut self, r: &Reading) {
        let to_save = r.output == CaptureOutput::SaveAs || self.settings.screenshots.auto_save;
        let answer = r.clip.as_ref().and_then(|f| f.answer);
        let i = self.closed.iter().position(|c| c.id == r.id);
        let mut capture = match i {
            Some(i) => self.closed.remove(i),
            None => ClosedCapture {
                unread: Some(to_save),
                ..ClosedCapture::new(r.id, r.bounds)
            },
        };
        if let Some((copy, _)) = answer {
            capture.copy = Some(copy);
        }
        self.closed.push(capture);
        if answer.is_some() {
            self.waiting.toast = self.closed_done(r.id);
        }
    }

    fn screenshots_folder(&self) -> Result<PathBuf, String> {
        let configured = &self.settings.screenshots.folder;
        if configured.is_empty() {
            snip_win::screenshots_folder()
                .map_err(|e| format!("the Screenshots folder is unknown ({e})"))
        } else {
            Ok(PathBuf::from(configured))
        }
    }

    /// The save worker can finish after the next copy.
    fn replace_last(&mut self, last: LastCapture) {
        if let Some(mut old) = self.last.replace(last)
            && old.saving
        {
            old.preview_open = false;
            self.waiting.earlier.push(old);
        }
    }

    fn capture_mut(&mut self, id: u64) -> Option<&mut LastCapture> {
        self.last
            .iter_mut()
            .chain(&mut self.waiting.earlier)
            .find(|c| c.id == id)
    }

    /// Saves a capture from its card or notification to `target`.
    fn queue_save(&mut self, capture: u64, target: SaveTarget, format: ImageFormat) {
        let picture = if let Some(f) = self.waiting.recovery.get_mut(capture) {
            // A previous attempt may already have used its warning.
            f.source.warning_area.get_or_insert_default();
            f.saving = true;
            f.dismissible = false;
            f.auto_save = false;
            SavePicture::notification(&f.source, format)
        } else if let Some(last) = self.capture_mut(capture) {
            SavePicture::Encode(Arc::clone(&last.bitmap), format)
        } else {
            return;
        };
        let sent = self.send_save(SaveJob {
            capture,
            picture,
            target,
            pin: None,
        });
        if let Some(c) = self.closed.iter_mut().find(|c| c.id == capture) {
            c.saving = sent;
        }
        if !sent {
            warn!(capture, stage = "queue", "capture: not saved");
        }
        if let Some(last) = self.capture_mut(capture) {
            last.saving = sent;
            if !sent {
                last.save_failed =
                    Some((SaveFailure::Other, "the saving thread cannot start".into()));
            }
        } else if !sent && let Some(f) = self.waiting.recovery.get_mut(capture) {
            f.saving = false;
            f.note = PreviewNote::SaveFailed {
                kind: SaveFailure::Other,
                reason: "the saving thread cannot start".into(),
            };
            f.offer = Offer::Waiting;
        }
    }

    /// Hands `job` to the saving thread, started for the first one. Whether it took it.
    fn send_save(&mut self, job: SaveJob) -> bool {
        EndBlock::cancel_retry();
        SaveWorker::send(&mut self.saver, job, || {
            SaveWorker::start(self.mailbox.clone())
        })
    }

    fn new_attempt(&mut self, id: u64) {
        if let Some(f) = self.waiting.recovery.get_mut(id) {
            f.dismissible = false;
        }
    }

    /// Before failure only an unchanged original can stand in for the pending write.
    fn resolve_capture(&mut self, id: u64, at: Instant, original: Option<PathBuf>) {
        let failure = self.waiting.recovery.get(id);
        if original.is_some() || failure.is_some_and(|f| at >= f.since) {
            self.finish_recovery(id);
        }
        let Some(path) = original else { return };
        self.pins.saved_name(id, &path);
        for (_, pin) in &mut self.pin_saves {
            if pin.id == id {
                pin.saved = Some(path.clone());
            }
        }
        if let Some(last) = self.capture_mut(id).filter(|c| c.saving) {
            last.saved = Some(path.clone());
            if let Some(k) = self.kept.get_mut(id) {
                k.saved = Some(path);
            }
        }
    }

    fn tell_editors_saved(&self, id: u64, path: &Path) {
        for e in self.editors.iter().filter(|e| e.capture_id() == Some(id)) {
            e.file_saved(path.to_owned());
        }
    }

    fn on_saved(&mut self, capture: u64, outcome: SaveOutcome) {
        EndBlock::cancel_retry();
        if let SaveOutcome::Saved(path) = &outcome {
            self.pins.saved_name(capture, path);
        }
        if let Some(f) = self.waiting.recovery.get_mut(capture).filter(|f| f.saving) {
            f.saving = false;
            match outcome {
                SaveOutcome::Saved(path) => {
                    self.finish_recovery(capture);
                    self.tell_editors_saved(capture, &path);
                }
                SaveOutcome::NeedsOtherFolder { reason, kind, .. } => {
                    f.note = PreviewNote::SaveFailed { reason, kind };
                    if !f.local && !self.settings.screenshots.preview_errors {
                        f.warning = Some(Warning::Ready);
                    }
                }
            }
            return;
        }
        if capture & PIN_SAVE != 0 {
            self.on_pin_saved(capture, outcome);
            return;
        }
        if let Some(c) = self.closed.iter_mut().find(|c| c.id == capture) {
            (c.saving, c.saved) = (false, matches!(outcome, SaveOutcome::Saved(_)));
        }
        self.capture_saved(capture, outcome);
        // A close status can still be due after the last preview has gone.
        if let Some((area, says)) = self.closed_done(capture) {
            self.show_toast(area, says);
        }
    }

    fn capture_saved(&mut self, capture: u64, outcome: SaveOutcome) {
        if let (SaveOutcome::Saved(path), Some(kept)) = (&outcome, self.kept.get_mut(capture)) {
            kept.saved = Some(path.clone());
        }
        let Some(last) = self.capture_mut(capture) else {
            return;
        };
        last.saving = false;
        match outcome {
            SaveOutcome::Saved(path) => {
                info!("capture: saved");
                last.saved = Some(path.clone());
                last.save_failed = None;
                // A slow Save as can finish after a newer capture. Only the current
                // one still wants its success preview. Failures always reach recovery.
                if !last.auto_save
                    && matches!(self.stage, Stage::Copying(id) | Stage::Answered(id, _) if id == capture)
                {
                    self.waiting.card = true;
                }
                self.tell_editors_saved(capture, &path);
                // A lock can keep an unwanted preview waiting indefinitely.
                // Until the clipboard answers it could still need an error card.
                if self.away()
                    && self.waiting.card
                    && !matches!(self.stage, Stage::Copying(id) if id == capture)
                    && let Some(last) = self.last.as_ref().filter(|l| l.id == capture)
                    && !preview_wanted(&last.note(), &self.settings.screenshots)
                {
                    self.waiting.card = false;
                }
            }
            // A user save of the unchanged original can beat this answer.
            SaveOutcome::NeedsOtherFolder { .. } if last.saved.is_some() => {}
            SaveOutcome::NeedsOtherFolder { reason, kind, .. } => {
                last.save_failed = Some((kind, reason));
                if let Some(i) = self.waiting.earlier.iter().position(|c| c.id == capture) {
                    let earlier = self.waiting.earlier.remove(i);
                    self.recover(earlier);
                } else {
                    self.show_preview();
                }
            }
        }
        self.forget_finished_capture();
    }

    /// Has the corner card of the last capture show on a later turn of the loop, once the
    /// copy has answered and the overlay does not need the UI thread (`show_waiting`). A
    /// card still showing then gives it its place: "Save elsewhere"
    /// coming to a capture's card does not enter again, nor does PrtScn's. A capture through
    /// the overlay drops the card before this (`on_read`, `withhold`), one still leaving
    /// over the overlay once its leave ends.
    fn show_preview(&mut self) {
        if let Some(last) = self.last.take_if(|last| last.save_failed.is_some()) {
            // A refused job or an early failure can still correct a pending toast.
            if let Some((_, says)) = &mut self.waiting.toast {
                *says = match *says {
                    ToastSays::CopiedAndSaved => ToastSays::Copied,
                    ToastSays::WindowCopiedAndSaved => ToastSays::WindowCopied,
                    other => other,
                };
            }
            self.waiting.card = false;
            if last.preview_open {
                self.preview = Preview::rest(self.take_preview());
            }
            self.recover(last);
            return;
        }
        // Save as gets a single final preview. Its copy toast need not wait.
        self.waiting.card = !self.last.as_ref().is_some_and(|l| l.saving && !l.auto_save);
    }

    /// Whether a capture's news goes to a Windows notification rather than the corner card:
    /// `[screenshots] notification = "windows"`, a notifier that works, and a session known
    /// to be unlocked, as Windows shows notifications on the lock screen.
    fn uses_notification(&self) -> bool {
        self.settings.screenshots.notification == Notification::Windows
            && self.locked == Some(false)
            && self.notifier.as_ref().is_some_and(|n| n.available())
    }

    /// Shows the corner card of the last capture now, if it should show, or hands its
    /// Windows notification to the notifier ([`App::uses_notification`]). True if either
    /// happened.
    fn show_card(&mut self) -> bool {
        if self.uses_notification() {
            return self.notify_last();
        }
        let card = self.last.as_mut().and_then(|last| {
            last.preview_open = false;
            let note = last.note();
            (last.corner_card && preview_wanted(&note, &self.settings.screenshots))
                .then(|| (last.id, note, last.auto_save, Arc::clone(&last.bitmap)))
        });
        let Some((id, note, auto_save, bitmap)) = card else {
            if !self.waiting.recovery.card_open() {
                self.preview = Preview::rest(self.take_preview());
            }
            return false;
        };
        let picture = crate::notify::Picture::Whole(bitmap);
        let shown = self.show_local_card(id, picture, note, auto_save, None);
        if let Some(last) = &mut self.last {
            last.preview_open = shown;
        }
        shown
    }

    /// A replacement takes the old window without a Dismissed callback.
    fn take_preview(&mut self) -> Option<Preview> {
        let replacing = self.preview.is_some();
        #[cfg(test)]
        let replacing = replacing || self.test_cards.is_some();
        if replacing {
            self.clip_card = None;
        }
        self.waiting.recovery.interrupt();
        self.preview.take()
    }

    fn show_local_card(
        &mut self,
        capture: u64,
        picture: crate::notify::Picture,
        note: PreviewNote,
        auto_save: bool,
        ticket: Option<u64>,
    ) -> bool {
        let old = if ticket.is_some() {
            self.preview.take()
        } else {
            self.take_preview()
        };
        let mb = self.mailbox.clone();
        let on_action = move |action| {
            mb.send(Event::Preview {
                capture,
                ticket,
                action,
            })
        };
        #[cfg(test)]
        if let Some(cards) = &self.test_cards {
            cards.send((capture, note)).unwrap();
            if ticket.is_some() {
                self.waiting.recovery.card_action = Some(Box::new(on_action));
            }
            return true;
        }
        let Some(overlay) = self
            .overlay
            .as_mut()
            .and_then(|o| o.device().ok().map(|_| o))
        else {
            self.preview = Preview::rest(old);
            return false;
        };
        self.preview = Preview::show(
            &overlay.renderer(),
            &self.card_slot,
            picture,
            note,
            auto_save,
            self.settings.screenshots.preview_seconds,
            on_action,
            old,
        )
        .inspect_err(|e| warn!("preview: cannot show: {e}"))
        .ok();
        self.preview.is_some()
    }

    /// Hands the Windows notification of the last capture to the notifier, if `preview`
    /// (or `preview_errors`) wants one: a channel send, the work is the notifier's thread's.
    /// The capture is kept for a click; the one that has to go for it loses its
    /// notification. Unlike the card, it is shown for a game's instant capture too: Windows
    /// holds it back while a full-screen game runs and leaves it in the notification centre.
    fn notify_last(&mut self) -> bool {
        if !self.waiting.recovery.card_open() {
            self.preview = Preview::rest(self.take_preview());
        }
        let (Some(last), Some(notifier)) = (self.last.as_mut(), self.notifier.as_mut()) else {
            return false;
        };
        last.preview_open = false;
        let note = last.note();
        if !preview_wanted(&note, &self.settings.screenshots) {
            return false;
        }
        if let Some(gone) = self.kept.keep(last.kept()) {
            notifier.withdraw(gone);
        }
        notifier.show(Notice {
            receipt: None,
            capture: last.id,
            note,
            auto_save: last.auto_save,
            picture: Arc::clone(&last.bitmap),
            copied_at: last.copied_at.take(),
            clip: None,
        });
        true
    }

    /// `n` did not go to Windows: refused (the notifier is unavailable from now on), or the
    /// session locked meanwhile, or may have. It shows as any notice does now, on the corner
    /// card or at the unlock. Only a failed save can outlive a newer copy. The capture
    /// comes back as the last one from the notice and the kept picture's file if it was
    /// already let go.
    fn on_notification_returned(&mut self, n: Notice) {
        if n.capture == FIRST_NOTIFICATION_ID {
            info!("first notification: not shown");
            return;
        }
        self.ask_whether_locked(false);
        if let Some(clip) = n.clip {
            if n.capture >= self.newest_clip {
                self.show_clip_notice(n.capture, clip, n.auto_save);
            }
            return;
        }
        if matches!(n.note, PreviewNote::SaveFailed { .. }) {
            self.windows_failure_ended(n.capture, false);
            return;
        }
        if self.waiting.recovery.get(n.capture).is_some()
            || n.capture != self.next_capture.saturating_sub(1)
            || self.last.as_ref().is_some_and(|l| l.id != n.capture)
        {
            return;
        }
        let Some(kept) = self.kept.get(n.capture) else {
            return;
        };
        let (saved, card, area) = (kept.saved.clone(), kept.corner_card, kept.warning_area);
        let last = self.last.get_or_insert_with(|| {
            let picture = Arc::clone(&n.picture);
            let mut l = LastCapture::new(n.capture, picture, false, n.auto_save, card);
            l.saved = saved;
            l.parts = kept.parts.clone();
            l.warning_area = area;
            l
        });
        match n.note {
            PreviewNote::SaveFailed { .. } => return,
            PreviewNote::CopyFailed | PreviewNote::SavedAfterCopyFailure => {
                last.copy = CopyEnd::Failed
            }
            PreviewNote::NewerCopy | PreviewNote::SavedAfterNewerCopy => last.copy = CopyEnd::Newer,
            PreviewNote::MaybeProtected => last.black = true,
            note @ PreviewNote::HidesItself { .. } => last.hidden = Some(note),
            PreviewNote::None
            | PreviewNote::SavedAs
            | PreviewNote::ClipSaved { .. }
            | PreviewNote::ClipMessage { .. } => {}
        }
        self.show_preview();
    }

    /// A click on a Windows notification, with the arguments of the part clicked: opens the
    /// editor on that capture as a click on the card does, or asks where to save it after a
    /// failed save. A capture no longer kept (Core started again since, or more captures
    /// came after it) opens nothing; that is logged.
    fn on_notification(&mut self, args: &str) {
        let Some((session, capture, click)) = parse_launch(args) else {
            log_rejected_notification(args);
            return;
        };
        let earlier_run = session != self.session;
        if !earlier_run && matches!(click, Click::Clip | Click::Folder | Click::CopyFile) {
            self.on_clip_click(capture, click);
            return;
        }
        if !earlier_run && let Some(f) = self.waiting.recovery.get(capture) {
            if click == Click::Open {
                self.open_kept(capture);
                return;
            }
            if click == Click::SaveElsewhere && f.offer == Offer::Windows {
                self.on_preview(capture, PreviewAction::SaveElsewhere);
            }
            return;
        }
        // Only a live Windows failure offer can request another write.
        if click == Click::SaveElsewhere {
            return;
        }
        if earlier_run || self.kept.get(capture).is_none() {
            info!(
                capture,
                earlier_run, "notification: that capture is no longer kept; nothing opens"
            );
            // As a recording's notice says when its clip is gone.
            self.problem_toast(crate::record_flow::CANNOT_OPEN);
            return;
        }
        info!(capture, ?click, "notification: clicked");
        if self.capture_mut(capture).is_some() {
            self.on_preview(capture, PreviewAction::Open);
            return;
        }
        self.open_kept(capture);
    }

    /// Opens an editor on a notification's `picture` (saved as `file` if it was), near the
    /// notification: Windows shows those on the primary monitor.
    fn open_notified_editor(
        &mut self,
        id: u64,
        picture: Arc<Bitmap>,
        file: Option<PathBuf>,
        area: Option<Rect>,
        parts: crate::overlay_window::Retained,
    ) {
        if let Some(editor) = self.editors.iter().find(|e| e.capture_id() == Some(id)) {
            editor.show_capture();
            return;
        }
        self.retire_offer(id);
        match self.open_editor(picture, file, None) {
            Ok(()) => {
                if let Some(e) = self.editors.last() {
                    e.captured(area, parts);
                    e.track_capture(id);
                }
            }
            Err(e) => warn!("notification: cannot open the editor: {e}"),
        }
    }

    /// Shows the "copied" toast on the monitor that holds most of `area`, saying `says`
    /// as soon as the copy has answered. One still showing gives it its place
    /// (no second entrance; [`Toast::show`]); a capture that opens the overlay drops it at
    /// once before this (`capture`, `clear_for_menu_capture`).
    fn show_toast(&mut self, area: Rect, says: ToastSays) {
        if self.locked == Some(true) {
            self.held.toast = Some((area, says));
            return;
        }
        #[cfg(test)]
        if let ToastSays::Say(_, line) = says {
            self.toasts_said.push(line);
        }
        self.waiting.interrupt_warning();
        self.try_toast(area, says);
    }

    fn try_toast(&mut self, area: Rect, says: ToastSays) -> bool {
        #[cfg(test)]
        if let Some(sink) = &self.test_toast {
            return sink.send(says).is_ok();
        }
        let old = self.toast.take();
        let Some(overlay) = self.overlay.as_mut() else {
            return false;
        };
        if let Err(e) = overlay.device() {
            warn!("toast: the renderer is lost: {e}");
            return false;
        }
        match Toast::show(&overlay.renderer(), &self.toast_slot, area, says, old) {
            Ok(t) => self.toast = Some(t),
            Err(e) => warn!("toast: cannot show: {e}"),
        }
        self.toast.is_some()
    }

    /// The hook saw the instant capture at `seen`. Only a window capture
    /// disarms the watch for Windows' own Alt+PrtScn.
    fn on_instant_capture(&mut self, request: InstantRequest, seen: Instant) {
        let now = Instant::now();
        self.trigger_at = Some(now);
        self.hook_ms = Some(snip_capture::ms(now.saturating_duration_since(seen)));
        if self.paused {
            self.ignored_trigger(request.trigger(), "paused");
            self.drop_warm(DropReason::Unused);
            return;
        }
        if request.window.is_some() {
            self.window_copy.disarm();
        }
        self.capture(Start::Instant(request));
    }

    // ---------- Windows' Alt+PrtScn ----------

    /// Alt+PrtScn went to Windows at `seen`: the first clipboard update with a bitmap within
    /// [`crate::window_copy::WINDOW_COPY_WAIT`] shows "Window copied to clipboard" on the
    /// monitor of the active window, which Windows copies. Only while the clipboard is
    /// listened to ([`App::sync_clipboard_listener`]: `copied_toast` on, not paused).
    fn on_window_copy(&mut self, seen: Instant) {
        if !self.clipboard_listening || self.overlay.is_none() {
            return;
        }
        let Some(area) = snip_win::active_window_area() else {
            return;
        };
        self.note_window_copy_hidden();
        self.window_copy.arm(seen, area);
    }

    /// The window Windows copies, while it is still the active one: one affinity read, its
    /// name only when it hides; the toast says so ([`window_copy_says`]).
    fn note_window_copy_hidden(&mut self) {
        self.window_copy_hidden = snip_win::foreground_hides();
        if let Some(h) = &self.window_copy_hidden {
            warn!(
                pid = h.pid,
                black = h.hides == snip_win::Hides::Black,
                "alt+prtscn: the active window hides itself from screenshots"
            );
        }
    }

    /// The clipboard changed. While an Alt+PrtScn the hook saw waits, the toast if it now
    /// holds a bitmap another program placed (only the formats and the owner are asked).
    /// Otherwise, over an administrator window, acknowledge Windows' own copy.
    /// Its size alone can never justify another capture, an overlay or a save.
    fn on_clipboard_changed(&mut self) {
        if !self.clipboard_listening || self.overlay.is_none() {
            return;
        }
        if self.window_copy.is_armed() {
            let shown = self
                .window_copy
                .on_update(Instant::now(), snip_win::clipboard_has_foreign_bitmap());
            if let Some((seen, area)) = shown {
                self.show_window_copy_toast(area, Some(ms_since(seen)));
                return;
            }
            if self.window_copy.is_armed() {
                // Something else was copied first; the key's copy may still come.
                return;
            }
        }
        let Some((kind, area, sequence)) = snip_win::elevated_copy(|| {
            if self.settings.shortcuts.take_print_screen
                && !self.delay_pending()
                && !self.routing.escape
                && !self.routing.keys
            {
                self.overlay.as_ref().map(|o| o.layout().virtual_bounds())
            } else {
                None
            }
        }) else {
            return;
        };
        if !self.window_copy.first_notice(sequence) {
            return;
        }
        match kind {
            snip_win::CopyKind::Window => {
                self.note_window_copy_hidden();
                self.show_window_copy_toast(area, None);
            }
            snip_win::CopyKind::Screen => {
                self.show_toast(area, ToastSays::Copied);
                info!(
                    shown = self.toast.is_some(),
                    "prtscn: administrator screen copy notice"
                );
            }
        }
    }

    /// "Window copied to clipboard" (or that the window hides itself) over `area`;
    /// `copied_ms` from the key to the copy when the hook saw the key.
    fn show_window_copy_toast(&mut self, area: Rect, copied_ms: Option<f64>) {
        let t = Instant::now();
        let says = window_copy_says(self.window_copy_hidden.as_ref());
        self.show_toast(area, says);
        info!(
            copied_ms,
            elevated = copied_ms.is_none(),
            hidden = self.window_copy_hidden.is_some(),
            toast_ms = ms_since(t),
            shown = self.toast.is_some(),
            "alt+prtscn: toast"
        );
    }

    /// Listens to the clipboard while copy notices can show: `copied_toast` on, not
    /// paused, keys in use and first run done (the hook's keys stand then). Each copy then
    /// wakes Core for two format queries, so an administrator window's copy, whose key the
    /// hook cannot see, is heard too. Call after anything that changes those.
    fn sync_clipboard_listener(&mut self) {
        let wanted = self.settings.screenshots.copied_toast
            && !self.paused
            && self.use_keys
            && self.first_run_done;
        if wanted == self.clipboard_listening {
            return;
        }
        match snip_win::listen_to_clipboard(self.hwnd.0 as isize, wanted) {
            Ok(()) => self.clipboard_listening = wanted,
            Err(e) if wanted => warn!("alt+prtscn: cannot listen to the clipboard: {e}"),
            // Removing failed: the window no longer listens anyway.
            Err(_) => self.clipboard_listening = false,
        }
        if !self.clipboard_listening {
            self.window_copy.disarm();
        }
    }

    fn on_preview(&mut self, capture: u64, action: PreviewAction) {
        if let Some(f) = self.waiting.recovery.get(capture) {
            if matches!(f.offer, Offer::Windows | Offer::Card(_)) {
                match action {
                    PreviewAction::Dismissed => self.finish_recovery(capture),
                    PreviewAction::Open => self.open_kept(capture),
                    PreviewAction::SaveElsewhere => {
                        self.retire_offer(capture);
                        self.save_elsewhere(capture);
                    }
                    PreviewAction::Folder | PreviewAction::Copy | PreviewAction::Share => {}
                }
            }
            return;
        }
        let Some(last) = self.capture_mut(capture) else {
            return;
        };
        if action == PreviewAction::Share {
            self.begin_card_share(capture, false);
            return;
        }
        let from = (action == PreviewAction::Open).then(|| editor_from_card(last));
        last.preview_open = false;
        // The capture's card has ended; a clicked one plays its leave and lets its window go
        // by itself. A recording's card shown since (it took the card's place, as each card
        // shows alone) stays.
        if self.clip_card.is_none() && !self.preview.as_ref().is_some_and(Preview::is_open) {
            self.preview = None;
        }
        match action {
            PreviewAction::Dismissed
            | PreviewAction::Folder
            | PreviewAction::Copy
            | PreviewAction::Share => {}
            PreviewAction::Open => {
                let Some(from) = from else { return };
                if from.file_coming || self.kept.get(capture).is_some() {
                    self.open_notified_editor(
                        capture,
                        from.picture,
                        from.file,
                        from.area,
                        from.parts,
                    );
                } else if let Err(e) = self.open_editor(from.picture, from.file, None) {
                    warn!("preview: cannot open the editor: {e}");
                } else if let Some(e) = self.editors.last() {
                    e.captured(from.area, from.parts);
                }
            }
            PreviewAction::SaveElsewhere => {
                self.save_elsewhere(capture);
            }
        }
        self.forget_finished_capture();
    }

    fn save_elsewhere(&mut self, capture: u64) {
        // The dialog is modal: an overlay still fading out would stop under it.
        if let Some(overlay) = self.overlay.as_mut() {
            overlay.end_exit();
        }
        let suggested = file_name(
            Kind::Screenshot,
            local_now(),
            extension(self.settings.screenshots.format),
        );
        let Some((path, format)) = self.choose_save_path(&suggested) else {
            return;
        };
        self.queue_save(
            capture,
            SaveTarget::Exact(Replacement::checked(path)),
            format,
        );
    }

    fn choose_save_path(&self, suggested: &str) -> Option<(PathBuf, ImageFormat)> {
        #[cfg(test)]
        if self.test_cards.is_some() || self.overlay.is_none() {
            return self
                .test_save_elsewhere
                .clone()
                .map(|path| (path, ImageFormat::Png));
        }
        snip_output::save_as_dialog_in(0, suggested, None)
    }

    // ---------- Pins ----------

    /// How many pictures are pinned to the screen (the tray menu's "Close all pins (N)").
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used only by this crate's tests")
    )]
    pub(crate) fn pin_count(&self) -> usize {
        self.pins.count()
    }

    /// Closes every pin, each fading out (the tray menu's and the pin menu's "Close all
    /// pins").
    pub(crate) fn close_all_pins(&mut self) {
        self.pins.close_all();
    }

    /// Hides every pin (the tray menu's "Hide pins", the pin menu's "Hide all pins"): each
    /// fades out, keeping its place, until [`App::show_pins`] or a new pin. A pin's menu
    /// leaves with them.
    pub(crate) fn hide_pins(&mut self) {
        if let Some((_, menu)) = &self.pin_menu {
            menu.leave();
        }
        self.pins.hide_all();
    }

    /// Shows the hidden pins again where they were (the tray menu's "Show pins (N)").
    pub(crate) fn show_pins(&mut self) {
        self.pins.show_all();
    }

    /// Brings back the last pin closed (the pin menu's and the tray menu's "Restore closed
    /// pin", Ctrl+Shift+T on a pin): its PNG decoded off this thread, then shown where it
    /// was, at its zoom and opacity, with a new pin's motion. Once: it is taken now.
    pub(crate) fn restore_pin(&mut self) {
        let Some(closed) = self.pins.take_closed() else {
            return;
        };
        let png = Arc::clone(&closed.png);
        self.decode_pin(png, move |app, bitmap| {
            let Some(renderer) = app.renderer.clone() else {
                return;
            };
            if let Err(e) = app.pins.restore(&renderer, &bitmap, closed) {
                warn!("pin: cannot bring it back: {e}");
            }
        });
    }

    /// "Pin from clipboard" (Home's New options, the tray menu, its key): the picture on the
    /// clipboard, read and decoded off this thread ([`snip_output::clipboard::paste_result`]), then
    /// pinned ([`App::on_clipboard_picture`]). False, and nothing done, while Pin to screen
    /// is off.
    pub(crate) fn pin_clipboard(&mut self) -> bool {
        if !self.settings.screenshots.pins {
            return false;
        }
        let spawned = self.spawn_picture(
            "snip-pin-paste",
            || {
                let started = Instant::now();
                use snip_output::clipboard::{PasteFailure, paste_result};
                match paste_result() {
                    Ok((b, format)) => {
                        info!(
                            format,
                            w = b.size.w,
                            h = b.size.h,
                            ms = ms_since(started),
                            "pin: clipboard picture read"
                        );
                        Some(fit_bitmap_side(b))
                    }
                    Err(PasteFailure::Empty) => {
                        info!(ms = ms_since(started), "pin: no picture on the clipboard");
                        None
                    }
                    Err(result) => {
                        warn!(
                            ?result,
                            ms = ms_since(started),
                            "pin: clipboard read failed"
                        );
                        None
                    }
                }
            },
            Self::on_clipboard_picture,
        );
        if let Err(e) = spawned {
            warn!("pin: cannot read the clipboard: {e}");
        }
        true
    }

    /// The clipboard's picture, read for "Pin from clipboard": pinned centred on the work
    /// area of the monitor under the pointer, at 100 % or zoomed out to fit 80 % of it, with
    /// a new pin's motion and the "Pinned to screen" toast; its PNG is made on a worker
    /// thread for its menu. No picture there: the toast says so, on that monitor.
    fn on_clipboard_picture(&mut self, picture: Option<Bitmap>) {
        if !self.settings.screenshots.pins {
            info!("pin: disabled before paste completed");
            return;
        }
        let pointer = snip_win::cursor_state()
            .map(|c| Point { x: c.x, y: c.y })
            .unwrap_or(Point { x: 0, y: 0 });
        let (monitor, scale_percent) = pin_monitor(pointer);
        let Some(bitmap) = picture else {
            self.show_toast(
                monitor,
                ToastSays::Say(
                    snip_render::ToastKind::Note,
                    snip_render::TOAST_TEXT_NO_PICTURE,
                ),
            );
            return;
        };
        let Some(renderer) = self.renderer.clone() else {
            return;
        };
        let work = pin_work_area(monitor);
        let (at, zoom) = clipboard_pin_place(bitmap.size, work, scale_percent);
        let id = match self.pins.pin_bitmap_zoomed(&renderer, &bitmap, at, zoom) {
            Ok(id) => id,
            Err(e) => {
                error!("pin: cannot pin the clipboard's picture: {e}");
                return;
            }
        };
        self.pins.set_opened_picture(id, true);
        info!(pin = id.0, zoom, "pin: pinned from the clipboard");
        if let Some(area) = self.pins.rect(id) {
            self.say_pinned(area);
        }
        self.encode_pin_png(id, Arc::new(bitmap));
    }

    /// Pins the capture of `region`, Quick markup's `drawing` painted in: the pin shows at
    /// once in the selection's place, its picture copied on the graphics card from the
    /// frozen monitors, on top of every topmost window, over the overlay's closing windows: the
    /// same pixels as their frozen picture there (and the drawing, which fades out with
    /// their marks), so what is seen is the pin landing, its ring settling, its shadow
    /// rising and its badge coming, while the dim fades out round it. Under them, their
    /// picture hid all of that until they hid. The picture is then read back
    /// as a capture's is, off the UI thread's path, for auto-save and the pin's PNG; nothing
    /// reaches the clipboard and no sound or card follows: the pin is the confirmation, and
    /// once the picture is back the toast says "Pinned to screen" ([`App::say_pinned`]).
    fn pin_capture(
        &mut self,
        region: Region,
        drawing: Option<Document>,
        mut source: CaptureSource,
        skip_hidden_scan: bool,
    ) {
        let started = Instant::now();
        let frozen = &mut source.frozen;
        // The pin and its saved picture need the same final pixels.
        let bounds = region.bounds();
        if frozen.clean_pending() {
            frozen.settle_for_output(bounds);
        }
        let pinned = match self.overlay.as_ref() {
            Some(overlay) => {
                let renderer = overlay.renderer();
                frozen_images(&renderer, frozen, bounds, false).and_then(|images| {
                    let parts: Vec<_> = images.iter().map(|(image, at)| (image, *at)).collect();
                    self.pins
                        .pin(&renderer, &parts, drawing.as_ref(), &region, &[])
                })
            }
            None => Err(WinError::new(
                "pin: no renderer",
                windows::Win32::Foundation::E_FAIL.0,
            )),
        };
        match pinned {
            Ok(pin) => {
                let ms = ms_since(started);
                info!(pin = pin.0, ms, "capture: pinned");
                self.pin_delivery = Some(pin);
                self.deliver(
                    region,
                    drawing,
                    CaptureOutput::Image,
                    source,
                    false,
                    skip_hidden_scan,
                );
                self.pin_delivery = None;
            }
            Err(e) => error!("capture: cannot pin the selection: {e}"),
        }
    }

    /// The picture of pinned capture `r` is back: saved as auto-save says (as any capture
    /// is), then encoded as the pin's PNG on a worker thread. The last capture, its card and
    /// the clipboard are left as they are.
    fn on_pin_read(&mut self, r: &Reading, pin: PinId, bitmap: Bitmap) {
        let id = r.id;
        self.pins.track_capture(pin, id);
        if self.stage == Stage::Reading(id) {
            self.stage = Stage::Idle;
        }
        if self
            .waiting
            .timing
            .as_ref()
            .is_some_and(|d| d.capture == id)
        {
            self.waiting.timing = None;
        }
        let bitmap = Arc::new(bitmap);
        let plan = file_plan(false, self.settings.screenshots.auto_save, || {
            self.screenshots_folder()
        });
        // A PNG auto-save hands its bytes to the pin: no encode of its own.
        let mut png_from_save = false;
        if !matches!(plan, FilePlan::Nothing | FilePlan::AskWhere) {
            // Keep the write independent of the pin's lifetime. Closing a pin
            // also clears its pending PNG and can happen before the reply.
            let mut last = LastCapture::new(id, Arc::clone(&bitmap), false, true, true);
            last.parts = r.parts.clone();
            last.warning_area = Some(r.bounds);
            if let FilePlan::AutoInto(folder) = plan {
                let format = self.settings.screenshots.format;
                let name = file_name(Kind::Screenshot, local_now(), extension(format));
                let job = pinned_save_job(id, Arc::clone(&bitmap), folder, name, format, pin);
                let shares = job.pin.is_some();
                last.saving = self.send_save(job);
                png_from_save = last.saving && shares;
                if !last.saving {
                    last.save_failed =
                        Some((SaveFailure::Other, "the saving thread cannot start".into()));
                }
            } else if let FilePlan::Cannot(reason) = plan {
                last.save_failed = Some((SaveFailure::FolderMissing, reason));
            }
            if last.saving {
                self.waiting.earlier.push(last);
            } else {
                self.recover(last);
            }
        }
        // As Copy's toast, once the picture is back: never during the overlay's fade.
        if let Some(area) = self.pins.rect(pin) {
            self.say_pinned(area);
        }
        if !png_from_save {
            self.encode_pin_png(pin, bitmap);
        }
    }

    /// A pin was made at `area` from a capture: the top toast says "Pinned to screen" on its
    /// monitor, with the Pin glyph, when `copied_toast` is on (as Copy's toast).
    fn say_pinned(&mut self, area: Rect) {
        if self.settings.screenshots.copied_toast {
            self.show_toast(
                area,
                ToastSays::Say(
                    snip_render::ToastKind::Pinned,
                    snip_render::TOAST_TEXT_PINNED,
                ),
            );
        }
    }

    /// Settles the pins' closes and hands their events on; makes a new spare pin window
    /// once one was used, when the overlay does not need the UI thread.
    fn serve_pins(&mut self) {
        // The overlay that holds the pins' chromes closed: they fade back in over its exit,
        // and are the pins' again once its windows are gone.
        if self.pins.is_covered() && !self.pins.lent_ahead() {
            let (open, fading) = self
                .overlay
                .as_ref()
                .map_or((false, false), |o| (o.is_open(), o.is_fading()));
            if fading {
                self.pins.reveal();
            } else if !open {
                self.pins.uncover();
            }
        }
        for event in self.pins.take_events() {
            self.on_pin_event(event);
        }
        // A pin could not show a change: if the device is lost, a new one is made here, and
        // `follow_device` (next in `drain`) makes every pin again, even when no other window
        // would have noticed.
        if self.pins.take_failed()
            && let Some(renderer) = self.renderer.clone()
        {
            self.mailbox.watch.working(Work::DEVICE);
            match renderer.recover_if_lost() {
                Ok(true) => info!("pin: the graphics device was lost and is made again"),
                Ok(false) => {}
                Err(e) => warn!("pin: cannot make the graphics device again: {e}"),
            }
        }
        // A pin that finished closing above may have parked its window.
        if !self.settings.screenshots.pins {
            self.pins.defer_spare();
        } else if self.pins.wants_spare()
            && let Some(o) = self
                .overlay
                .as_ref()
                .filter(|o| !o.is_open() && !o.is_fading())
        {
            let renderer = o.renderer();
            self.pins.prepare_spare(&renderer);
        }
    }

    /// What happened to a pin. The pin settles its own input (drag, zoom, opacity, close,
    /// its close button); its chrome comes with it, its label shows its zoom
    /// and opacity, and its menu and keys answer here.
    fn on_pin_event(&mut self, event: PinEvent) {
        debug!(?event, "pin");
        let renderer = self.renderer.clone();
        match event {
            PinEvent::HoverEnter(id) | PinEvent::DpiChanged { id, .. } => {
                // The count as the settings have it (the file may have been edited).
                self.pins
                    .set_hint_shown(self.settings.screenshots.pin_hint_shown);
                if let Some(r) = &renderer {
                    self.pins.show_chrome(r, id);
                }
            }
            PinEvent::Hint { id, at } => {
                if self.pin_menu.is_none()
                    && let Some(r) = &renderer
                    && let Some(times) = self.pins.show_hint(r, id, at)
                {
                    self.remember_pin_hint(times);
                }
            }
            PinEvent::ThroughTip { id, at } => {
                if self.pin_menu.is_none()
                    && let Some(r) = &renderer
                {
                    self.pins.show_through_tip(r, id, at);
                }
            }
            PinEvent::Zoomed { id, zoom, .. } => {
                // Zooming is what the hint teaches: it shows no more.
                if self.pins.hint_done() {
                    self.remember_pin_hint(crate::pin::PIN_HINT_TIMES);
                }
                if let Some(r) = &renderer {
                    let percent = (zoom * 100.0).round() as u32;
                    self.pins.show_label(r, id, &format!("{percent}%"));
                }
            }
            PinEvent::Opacity { id, percent } => {
                if let Some(r) = &renderer {
                    self.pins.show_label(r, id, &format!("Opacity {percent}%"));
                }
            }
            PinEvent::ContextMenu { id, at } => self.open_pin_menu(id, at),
            PinEvent::DragOut { id, at } => self.pin_request(id, PinRequest::DragOut(at)),
            PinEvent::Key {
                id,
                vk,
                ctrl,
                shift,
            } => {
                if let Some(action) = pin_key(vk, ctrl, shift) {
                    self.on_pin_action(id, action);
                }
            }
            PinEvent::Closing(id) => {
                // Its menu leaves as the pin fades (the frame loop drops it once gone).
                if let Some((menu_id, menu)) = &self.pin_menu
                    && *menu_id == id
                {
                    menu.leave();
                }
            }
            PinEvent::HoverLeave(_)
            | PinEvent::Focus { .. }
            | PinEvent::Moved { .. }
            | PinEvent::ClickThrough { .. } => {}
            // Pins can outlive an idle trim. Their surfaces have just
            // been released, so give the driver another idle period.
            PinEvent::Closed(_) => self.idle_trim.mark_used(),
        }
    }

    /// Opens pin `id`'s menu at `at` (the pointer, or its corner from the keyboard).
    fn open_pin_menu(&mut self, id: PinId, at: Point) {
        // A menu still showing leaves under the new one ([`TrayMenuWindow::over`]).
        let old = self.pin_menu.take().map(|(_, menu)| menu);
        let Some(renderer) = self.renderer.clone() else {
            return;
        };
        let content = snip_render::TrayMenuContent {
            pin_opacity: Some(self.pins.opacity(id).unwrap_or(100)),
            restore: self.pins.can_restore(),
            ..Default::default()
        };
        let mb = self.mailbox.clone();
        let opened = TrayMenuWindow::open(
            &renderer,
            &self.pin_menu_slot,
            at,
            None,
            content,
            move |item, opacity| {
                if let Some(action) = pin_menu_action(item, opacity) {
                    mb.send(Event::Call(Box::new(move |app: &mut App| {
                        app.on_pin_action(id, action);
                    })));
                }
            },
        );
        match opened {
            Ok(menu) => {
                if let Some(old) = old {
                    menu.over(old);
                }
                self.pin_menu = Some((id, menu));
            }
            Err(e) => warn!("pin: cannot open its menu: {e}"),
        }
    }

    /// Does `action` to pin `id`, from its menu or its keys.
    fn on_pin_action(&mut self, id: PinId, action: PinAction) {
        match action {
            PinAction::Copy => {
                self.pin_request(id, PinRequest::Copy(snip_output::ClipTicket::now()));
            }
            PinAction::SaveAs => self.pin_request(id, PinRequest::SaveAs),
            PinAction::Edit => self.pin_request(id, PinRequest::Edit),
            PinAction::Zoom100 => self.pins.set_zoom(id, 1.0),
            PinAction::ZoomBy(n) => self.pins.zoom_by(id, n),
            PinAction::Opacity(percent) => self.pins.set_opacity(id, percent),
            PinAction::Close => self.pins.close(id),
            PinAction::CloseAll => self.close_all_pins(),
            PinAction::ClickThrough => self.pins.set_click_through(id, true),
            PinAction::Restore => self.restore_pin(),
            PinAction::HideAll => self.hide_pins(),
            PinAction::Menu => {
                if let Some(r) = self.pins.rect(id) {
                    self.open_pin_menu(
                        id,
                        Point {
                            x: r.left + 12,
                            y: r.top + 12,
                        },
                    );
                }
            }
        }
    }

    /// Copy, Save as or Open in editor for pin `id`: done now when its PNG is there, else
    /// kept until it comes ([`PinManager::wait_for_png`], [`App::encode_pin_png`]).
    fn pin_request(&mut self, id: PinId, request: PinRequest) {
        let Some(area) = self.pins.rect(id) else {
            return;
        };
        let Some(png) = self.pins.png(id) else {
            if self.pins.wait_for_png(id, request) {
                info!(pin = id.0, "pin: waits for its picture");
            } else if self.pins.png_unavailable(id) {
                let problem = snip_render::ToastKind::Problem;
                match request {
                    PinRequest::Copy(_) => self.say_pin_copied(CopyEnd::Failed, area),
                    PinRequest::SaveAs => self.show_toast(
                        area,
                        ToastSays::Say(problem, crate::editor_window::SAVE_FAILED),
                    ),
                    PinRequest::Edit => self.show_toast(
                        area,
                        ToastSays::Say(problem, crate::open_picture::OPEN_BUSY),
                    ),
                    PinRequest::DragOut(_) if crate::win_input::main_button_held() => {
                        self.say_drag_failed(id);
                    }
                    PinRequest::DragOut(_) => {}
                }
            }
            return;
        };
        match request {
            PinRequest::Copy(ticket) => self.copy_pin(png, area, ticket),
            PinRequest::SaveAs => self.save_pin_as(id, png, area),
            PinRequest::Edit => self.edit_pin(id, png, area),
            PinRequest::DragOut(at) => self.drag_pin_out(id, png, at),
        }
    }

    /// Ctrl+drag on pin `id` passed its threshold, pressed `at` in its window: its PNG is
    /// written to the temporary folder (auto-save off's, whose files go after a day) and
    /// dragged out as that file and as a picture ([`snip_output::drag_out`]), the pin
    /// staying where it is. Only while the main button is still down: a drag that waited for
    /// the PNG past the release does nothing. A file not dropped anywhere is removed.
    fn drag_pin_out(&mut self, id: PinId, png: Arc<Vec<u8>>, at: Point) {
        // The button now, not as this thread's messages last saw it: the release may still
        // be queued behind the PNG's arrival.
        if !crate::win_input::main_button_held() {
            info!(
                pin = id.0,
                "pin: the drag out ended before its picture came"
            );
            return;
        }
        let started = Instant::now();
        let folder = snip_ipc::temporary_recordings_folder(&self.data_dir);
        let source = self.pins.transfer_name(id);
        let thumb = self.pins.thumb(id);
        let offset = match (thumb.as_deref(), self.pins.rect(id)) {
            (Some(t), Some(r)) => (
                at.x * t.size.w as i32 / (r.width() as i32).max(1),
                at.y * t.size.h as i32 / (r.height() as i32).max(1),
            ),
            _ => (0, 0),
        };
        match drag_png(&folder, source.as_deref(), png.as_slice(), |path| {
            info!(pin = id.0, ms = ms_since(started), "pin: dragged out");
            snip_output::drag_out(path, &png, thumb.as_deref(), offset)
        }) {
            Ok(Ok(true)) => info!(pin = id.0, "pin: dropped"),
            Ok(Ok(false)) => info!(pin = id.0, "pin: drag finished"),
            Ok(Err(e)) => {
                warn!("pin: cannot drag it out: {e}");
                self.say_drag_failed(id);
            }
            Err(e) => {
                warn!(kind=?e.kind(), "pin: cannot write its picture to drag it out");
                self.say_drag_failed(id);
            }
        }
    }

    /// Dragging pin `id` out to another app failed: the toast on its monitor says so.
    fn say_drag_failed(&mut self, id: PinId) {
        if let Some(area) = self.pins.rect(id) {
            let problem = snip_render::ToastKind::Problem;
            self.show_toast(area, ToastSays::Say(problem, DRAG_FAILED));
        }
    }

    /// "Copy", asked for at `ticket`: the pin's picture (its PNG, the pin at `area`) to the
    /// clipboard, decoded off this thread; then the toast confirms it
    /// ([`App::say_pin_copied`]).
    fn copy_pin(&mut self, png: Arc<Vec<u8>>, area: Rect, ticket: snip_output::ClipTicket) {
        let mb = self.mailbox.clone();
        let spawned = std::thread::Builder::new()
            .name("snip-pin-copy".into())
            .spawn(move || {
                let copied = CopyEnd::from(&snip_output::clipboard::copy_pin_png(png, ticket));
                mb.send(Event::Call(Box::new(move |app: &mut App| {
                    app.say_pin_copied(copied, area);
                })));
            });
        if let Err(e) = spawned {
            warn!("pin: cannot copy: {e}");
        }
    }

    /// A pin's picture went to the clipboard (`copied`) or could not, the pin at `area`: the
    /// top toast on its monitor says "Copied to clipboard" when the `copied_toast` setting is
    /// on, as a capture's copy does (a pin has no bar to say it under); a failure always
    /// says so, and a newer copy in its place nothing.
    fn say_pin_copied(&mut self, copied: CopyEnd, area: Rect) {
        let says = match copied {
            CopyEnd::Copied if self.settings.screenshots.copied_toast => {
                ToastSays::Say(snip_render::ToastKind::Done, crate::record_flow::COPIED)
            }
            CopyEnd::Copied | CopyEnd::Newer => return,
            CopyEnd::Failed => copy_failed_toast(),
        };
        self.show_toast(area, says);
    }

    /// Decodes the pin's PNG on a worker thread, then hands the picture to `then` on this
    /// one.
    fn decode_pin(
        &self,
        png: Arc<Vec<u8>>,
        then: impl FnOnce(&mut App, Arc<Bitmap>) + Send + 'static,
    ) {
        let spawned = self.spawn_picture(
            "snip-pin-decode",
            move || snip_output::encode::decode_png(&png),
            move |app, bitmap| match bitmap {
                Some(bitmap) => then(app, Arc::new(bitmap)),
                None => warn!("pin: cannot read its picture back"),
            },
        );
        if let Err(e) = spawned {
            warn!("pin: cannot read its picture back: {e}");
        }
    }

    /// The pin owns its Save as dialog so the dialog stays above it.
    fn save_pin_as(&mut self, id: PinId, png: Arc<Vec<u8>>, area: Rect) {
        let suggested = file_name(
            Kind::Screenshot,
            local_now(),
            extension(self.settings.screenshots.format),
        );
        let owner = self.pins.hwnd(id).unwrap_or(0);
        let Some((path, format)) = snip_output::save_as_dialog_in(owner, &suggested, None) else {
            return;
        };
        self.save_pin_to(id, png, path, format, area);
    }

    /// Queue the whole save now, including any decode. Session end waits for this
    /// worker and cannot dispatch another UI callback to start a write.
    fn save_pin_to(
        &mut self,
        pin: PinId,
        png: Arc<Vec<u8>>,
        path: PathBuf,
        format: ImageFormat,
        area: Rect,
    ) {
        let capture = PIN_SAVE | self.next_pin_save;
        self.next_pin_save += 1;
        let id = self.pins.picture_id(pin);
        self.new_attempt(id);
        self.pin_saves
            .push((capture, Kept::pin(id, Arc::clone(&png), area)));
        let sent = self.send_save(SaveJob {
            capture,
            picture: SavePicture::Pin(png, format),
            target: SaveTarget::Exact(Replacement::checked(path)),
            pin: None,
        });
        if !sent {
            self.on_pin_saved(
                capture,
                SaveOutcome::NeedsOtherFolder {
                    reason: "the saving thread cannot start".to_owned(),
                    stage: snip_output::SaveStage::Queue,
                    code: None,
                    kind: SaveFailure::Other,
                },
            );
        }
    }

    fn on_pin_saved(&mut self, capture: u64, outcome: SaveOutcome) {
        let Some(i) = self.pin_saves.iter().position(|save| save.0 == capture) else {
            return;
        };
        let (_, source) = self.pin_saves.swap_remove(i);
        match outcome {
            SaveOutcome::Saved(path) => {
                info!("pin: saved");
                self.resolve_capture(source.id, Instant::now(), Some(path));
            }
            SaveOutcome::NeedsOtherFolder { kind, .. } if source.saved.is_some() => {
                self.show_toast(
                    source.warning_area.unwrap_or_default(),
                    ToastSays::Say(
                        snip_render::ToastKind::Problem,
                        crate::editor_window::save_failed_text(kind),
                    ),
                );
            }
            SaveOutcome::NeedsOtherFolder {
                reason,
                kind,
                stage,
                ..
            } => {
                warn!(capture, ?stage, "pin: not saved");
                self.recover_source(source, PreviewNote::SaveFailed { reason, kind }, false);
            }
        }
    }

    /// "Open in editor": the pin's picture in a new editor window, near the pin; the pin
    /// stays. The picture is decoded off this thread.
    fn edit_pin(&mut self, pin: PinId, png: Arc<Vec<u8>>, area: Rect) {
        let id = self.pins.picture_id(pin);
        let source = if self.pins.opened_picture(pin) {
            EditorSource::Artwork
        } else {
            EditorSource::Capture
        };
        let name = self.pins.transfer_name(pin);
        self.decode_pin(png, move |app, bitmap| {
            if let Err(e) = app.open_editor_while(bitmap, None, Some(area), source, name, &|| true)
            {
                warn!("pin: cannot open the editor: {e}");
            } else if let Some(editor) = app.editors.last() {
                editor.track_capture(id);
                app.retire_offer(id);
            }
        });
    }

    /// [`App::pin_from_editor`] of a picture longer than a pin's layer can be (one bitmap of
    /// the graphics card, [`MAX_BITMAP_SIDE`]) either way: flattened now, scaled down to fit
    /// as a clipboard picture is ([`fit_bitmap_side`], on a worker thread) and pinned as one,
    /// zoomed out to fit the work area, centred where the editor shows it.
    fn pin_large_from_editor(
        &mut self,
        editor: PinEditor,
        src: crate::PinSource,
        renderer: &Renderer,
    ) {
        let centre = Point {
            x: (src.shown.left + src.shown.right) / 2,
            y: (src.shown.top + src.shown.bottom) / 2,
        };
        match src.drawing.picture_change() {
            PictureChange::Original => {
                self.fit_large_pin(editor, centre, LargePin::Original(src.picture));
                return;
            }
            PictureChange::Crop => {
                self.fit_large_pin(
                    editor,
                    centre,
                    LargePin::Crop {
                        original: src.picture,
                        bounds: src.part,
                        rows: None,
                    },
                );
                return;
            }
            PictureChange::Paint => {}
        }
        let mut strip = None;
        let work = if let Some((area, work)) = snip_render::start_painted_strip(
            renderer,
            &src.picture,
            &src.image,
            &src.drawing,
            src.part,
        ) {
            strip = Some(PinStrip {
                original: src.picture,
                crop: src.part,
                area,
            });
            Ok(work)
        } else {
            // Paint and read back band by band on later turns.
            snip_render::start_flatten_image(
                renderer,
                &src.picture,
                &src.image,
                src.drawing,
                Point { x: 0, y: 0 },
                &Region::Rect(src.part),
                None,
            )
        };
        match work {
            Ok(mut work) => {
                work.wake_with(self.mailbox.waker());
                let mut pin = PinWork::new(PinFlat::Large { editor, centre }, work);
                pin.strip = strip;
                self.pin_flattens.push(pin);
                self.poll_pin_flattens();
            }
            Err(e) => self.editor_pin_failed(editor, &e),
        }
    }

    /// A picture asked for with "Pin to screen" in `editor` never became a pin: the editor's
    /// toast says so (if it is still open), as nothing else would show it.
    fn editor_pin_failed(&self, editor: PinEditor, why: &dyn std::fmt::Display) {
        error!("editor: cannot pin the picture: {why}");
        if let Some(e) = self.editors.iter().find(|e| e.hwnd() == editor.hwnd) {
            e.say_pin_failed();
        }
    }

    /// Scales a picture too large for a pin down to fit ([`fit_bitmap_side`], on a worker
    /// thread) and pins it ([`App::on_large_editor_pin`]).
    fn fit_large_pin(&mut self, editor: PinEditor, centre: Point, picture: LargePin) {
        let ready = editor.clone();
        let spawned = self.spawn_picture(
            "snip-pin-fit",
            move || {
                let started = Instant::now();
                let fitted = match picture {
                    LargePin::Flat(b) => fit_bitmap_side(b),
                    LargePin::Original(picture) => fit_bitmap_side_of(&picture),
                    LargePin::Crop {
                        original,
                        bounds,
                        rows,
                    } => {
                        let max = snip_geometry::Size {
                            w: MAX_BITMAP_SIDE,
                            h: MAX_BITMAP_SIDE,
                        };
                        let strip = rows.as_ref().map(|(area, pixels)| (*area, pixels));
                        let fitted =
                            snip_render::thumbnail_with_strip(&original, bounds, strip, max);
                        info!(
                            w = fitted.size.w,
                            h = fitted.size.h,
                            "pin: clipboard picture scaled down to fit the graphics card"
                        );
                        fitted
                    }
                };
                info!(
                    ms = ms_since(started),
                    "editor: large picture scaled down to pin"
                );
                fitted
            },
            move |app, fitted| app.on_large_editor_pin(ready, fitted, centre),
        );
        if let Err(e) = spawned {
            self.editor_pin_failed(editor, &e);
        }
    }

    /// The scaled-down picture of [`App::pin_large_from_editor`], pinned centred on
    /// `centre` (kept on its monitor's work area) at the zoom that fits it as a clipboard
    /// picture's; the editor (`editor`, if still open) says so.
    fn on_large_editor_pin(&mut self, editor: PinEditor, bitmap: Bitmap, centre: Point) {
        if !self.settings.screenshots.pins {
            // As the pins already open, which went with the setting: but not without a word.
            self.editor_pin_failed(editor, &"pins were turned off meanwhile");
            return;
        }
        let Some(renderer) = self.renderer.clone() else {
            self.editor_pin_failed(editor, &"renderer unavailable");
            return;
        };
        let (monitor, scale_percent) = pin_monitor(centre);
        let work = pin_work_area(monitor);
        let (placed, zoom) = clipboard_pin_place(bitmap.size, work, scale_percent);
        // Centred on the editor's view as far as the work area lets it, not the monitor's.
        let shown = snip_geometry::pin_size(bitmap.size, zoom);
        let (w, h) = (shown.w as i32, shown.h as i32);
        let keep = |c: i32, half: i32, lo: i32, hi: i32, fallback: i32| {
            if hi - lo < 2 * half {
                fallback
            } else {
                (c - half).clamp(lo, hi - 2 * half)
            }
        };
        let at = Point {
            x: keep(centre.x, w / 2, work.left, work.right, placed.x),
            y: keep(centre.y, h / 2, work.top, work.bottom, placed.y),
        };
        let id = match self.pins.pin_bitmap_zoomed(&renderer, &bitmap, at, zoom) {
            Ok(id) => id,
            Err(e) => {
                self.editor_pin_failed(editor, &e);
                return;
            }
        };
        self.pins.set_transfer_name(id, editor.name);
        self.pins.set_opened_picture(id, editor.opened_picture);
        info!(pin = id.0, zoom, "editor: pinned, scaled down");
        if self.settings.screenshots.copied_toast
            && let Some(e) = self.editors.iter().find(|e| e.hwnd() == editor.hwnd)
        {
            e.say_pinned();
        }
        self.encode_pin_png(id, Arc::new(bitmap));
    }

    /// The pin texture and its eventual drag-out PNG share the final bitmap.
    fn show_framed_pin(
        &mut self,
        editor: PinEditor,
        shown: Rect,
        fitted: bool,
        pixels: Option<Arc<Bitmap>>,
    ) {
        let Some(pixels) = pixels else {
            self.editor_pin_failed(editor, &"cannot compose frame");
            return;
        };
        let centre = Point {
            x: (shown.left + shown.right) / 2,
            y: (shown.top + shown.bottom) / 2,
        };
        if fitted {
            self.on_large_editor_pin(editor, Arc::unwrap_or_clone(pixels), centre);
            return;
        }
        if !self.settings.screenshots.pins {
            self.editor_pin_failed(editor, &"pins were turned off meanwhile");
            return;
        }
        let Some(renderer) = self.renderer.clone() else {
            self.editor_pin_failed(editor, &"renderer unavailable");
            return;
        };
        let size = pixels.size;
        let region = Region::Rect(Rect {
            left: 0,
            top: 0,
            right: size.w as i32,
            bottom: size.h as i32,
        });
        let at = Point {
            x: centre.x - size.w as i32 / 2,
            y: centre.y - size.h as i32 / 2,
        };
        let placed = renderer.image_of(&pixels).and_then(|image| {
            self.pins.pin_at(
                &renderer,
                &[(&image, Point { x: 0, y: 0 })],
                None,
                &region,
                at,
                Some(shown),
            )
        });
        let id = match placed {
            Ok(id) => id,
            Err(e) => {
                self.editor_pin_failed(editor, &e);
                return;
            }
        };
        self.pins.set_transfer_name(id, editor.name);
        self.pins.set_opened_picture(id, true);
        if self.settings.screenshots.copied_toast
            && let Some(e) = self.editors.iter().find(|e| e.hwnd() == editor.hwnd)
        {
            e.say_pinned();
        }
        self.encode_pin_png(id, pixels);
    }

    /// "Pin to screen" in editor `i` (its More menu, Ctrl+T): its picture as it is now,
    /// drawing and crop in, pinned at 100 % centred where the editor shows it, growing out
    /// of the editor's view; the editor stays. The PNG follows from a read-back.
    fn pin_from_editor(&mut self, i: usize) {
        if !self.settings.screenshots.pins {
            return;
        }
        let Some(window) = self.editors.get(i) else {
            return;
        };
        let Some(renderer) = self.renderer.clone() else {
            window.say_pin_failed();
            return;
        };
        let Some(src) = dispatch_editor_pin(window, |input, shown, fitted| {
            let editor = PinEditor {
                name: window.transfer_name(),
                hwnd: window.hwnd(),
                opened_picture: true,
            };
            let ready = editor.clone();
            if let Err(e) = self.spawn_picture(
                "frame-pin",
                move || framed_pin_pixels(input, fitted),
                move |app, pixels| app.show_framed_pin(ready, shown, fitted, pixels),
            ) {
                self.editor_pin_failed(editor, &e);
            }
        }) else {
            return;
        };
        let editor = PinEditor {
            name: window.transfer_name(),
            hwnd: window.hwnd(),
            opened_picture: src.opened_picture,
        };
        let size = src.part.size();
        if size.w > MAX_BITMAP_SIDE || size.h > MAX_BITMAP_SIDE {
            self.pin_large_from_editor(editor, src, &renderer);
            return;
        }
        let at = Point {
            x: (src.shown.left + src.shown.right) / 2 - size.w as i32 / 2,
            y: (src.shown.top + src.shown.bottom) / 2 - size.h as i32 / 2,
        };
        let region = Region::Rect(src.part);
        let parts = [(&src.image, Point { x: 0, y: 0 })];
        let pinned = self.pins.pin_at(
            &renderer,
            &parts,
            Some(&src.drawing),
            &region,
            at,
            Some(src.shown),
        );
        let id = match pinned {
            Ok(id) => id,
            Err(e) => {
                self.editor_pin_failed(editor, &e);
                return;
            }
        };
        self.pins.set_transfer_name(id, editor.name);
        self.pins.set_opened_picture(id, editor.opened_picture);
        info!(pin = id.0, "editor: pinned");
        // The editor stays: its own toast under its command row says it, as its Copy does.
        if self.settings.screenshots.copied_toast {
            window.say_pinned();
        }
        if crate::editor_window::uses_original_pixels(&src.drawing) {
            if let Some(capture) = window.capture_id() {
                self.pins.track_capture(id, capture);
            }
            self.encode_pin_png(id, src.picture);
            return;
        }
        // The PNG's pixels come back from the graphics card on a later turn, never waited
        // for here ([`App::poll_pin_flattens`]).
        match snip_render::start_flatten_image(
            &renderer,
            &src.picture,
            &src.image,
            &src.drawing,
            Point { x: 0, y: 0 },
            &region,
            None,
        ) {
            Ok(work) => {
                self.pin_flattens.push(PinWork::new(PinFlat::Png(id), work));
                self.poll_pin_flattens();
            }
            Err(e) => {
                warn!("pin: no PNG for its menu: {e}");
                self.pin_png_failed(id);
            }
        }
    }

    /// Takes the editors' pinned pictures that are back from the graphics card, without
    /// waiting (waiting once the card is stuck: [`PinWork::take`]), and encodes each as its
    /// pin's PNG.
    fn poll_pin_flattens(&mut self) {
        self.poll_pin_flattens_at(Instant::now());
    }

    fn poll_pin_flattens_at(&mut self, now: Instant) {
        let mut i = 0;
        while let Some(pin) = self.pin_flattens.get_mut(i) {
            let result = match pin.take(now) {
                Ok(None) => {
                    i += 1;
                    continue;
                }
                Ok(Some(bitmap)) => Ok(bitmap),
                Err(e) => Err(e),
            };
            let pin = self.pin_flattens.swap_remove(i);
            match (result, pin.what) {
                (Ok(bitmap), PinFlat::Png(id)) => {
                    self.encode_pin_png(id, Arc::new(bitmap));
                }
                (Ok(bitmap), PinFlat::Large { editor, centre }) => {
                    let picture = match pin.strip {
                        Some(strip) => LargePin::Crop {
                            original: strip.original,
                            bounds: strip.crop,
                            rows: Some((strip.area, bitmap)),
                        },
                        None => LargePin::Flat(bitmap),
                    };
                    self.fit_large_pin(editor, centre, picture);
                }
                (Err(e), PinFlat::Png(id)) => {
                    warn!(pin = id.0, "pin: no PNG for its menu: {e}");
                    self.pin_png_failed(id);
                }
                (Err(e), PinFlat::Large { editor, .. }) => {
                    self.editor_pin_failed(editor, &e);
                }
            }
        }
    }

    /// Encodes the pin's PNG on a worker thread, for its menu's actions, and its drag image.
    fn encode_pin_png(&mut self, pin: PinId, bitmap: Arc<Bitmap>) {
        let mb = self.mailbox.clone();
        let spawned = std::thread::Builder::new()
            .name("snip-pin-png".into())
            .spawn(move || {
                let png = Arc::new(snip_output::encode_png(&bitmap));
                // Its drag image, here too: a drag out only writes the file.
                let thumb = snip_output::drag_thumbnail(&bitmap);
                mb.send(Event::Call(Box::new(move |app: &mut App| {
                    app.pin_png_made(pin, png, thumb);
                })));
            });
        if let Err(e) = spawned {
            warn!("pin: cannot encode its picture: {e}");
            self.pin_png_failed(pin);
        }
    }

    /// The visible pin stays, but no menu action can wait for this read or encode.
    fn pin_png_failed(&mut self, pin: PinId) {
        if let Some(request) = self.pins.fail_png(pin) {
            self.pin_request(pin, request);
        }
    }

    /// The pin's PNG and drag image are made (by its own encode, or by the auto-save of
    /// its capture): what was asked of the pin while it waited is done now.
    fn pin_png_made(&mut self, pin: PinId, png: Arc<Vec<u8>>, thumb: Bitmap) {
        if png.is_empty() {
            self.pin_png_failed(pin);
            return;
        }
        self.pins.set_thumb(pin, thumb);
        if let Some(request) = self.pins.set_png(pin, png) {
            self.pin_request(pin, request);
        }
    }

    /// Lets go of the last picture once its preview is gone (and none waits to show) and
    /// nothing saves it.
    fn forget_finished_capture(&mut self) {
        self.waiting.earlier.retain(|c| c.saving);
        if !self.waiting.card
            && self
                .last
                .as_ref()
                .is_some_and(|l| !l.saving && !l.preview_open)
        {
            self.last = None;
        }
    }

    // ---------- Settings ----------

    /// [`App::apply_reloaded_settings`] for the pipe, whose `Ok` means applied: false, with
    /// nothing done, when Core wrote a setting after `loaded` was read (read it again).
    pub(crate) fn apply_current_settings(&mut self, look: SettingsLook) -> bool {
        if matches!(look.found, SettingsFound::Good(..))
            && look.write_gen != self.settings_write_gen.load(Ordering::Acquire)
        {
            return false;
        }
        self.apply_reloaded_settings(look);
        true
    }

    /// During an overlay a file change may be deferred. Show neither switch as
    /// settled until the two sources agree.
    pub(crate) fn recording_audio(&self) -> Option<snip_ipc::RecordingAudio> {
        let audio = |s: &Settings| snip_ipc::RecordingAudio {
            microphone: s.recording.microphone,
            system_sound: s.recording.system_sound,
        };
        let live = audio(&self.settings);
        self.deferred
            .as_ref()
            .is_none_or(|s| audio(s) == live)
            .then_some(live)
    }

    /// Whether no look begun after the one numbered `order` was used: what an older one
    /// found is out of date.
    fn is_newest_look(&self, order: u64) -> bool {
        order >= self.settings_look
    }

    /// Apply the off-thread read or request a fresh one if a local write overtook it.
    pub(crate) fn apply_reloaded_settings(&mut self, look: SettingsLook) {
        if !self.is_newest_look(look.order) {
            info!("settings: an older look at the file came late; not used");
            self.retry_failed_keys();
            return;
        }
        self.settings_look = look.order;
        self.settings_retries = 0;
        match look.found {
            SettingsFound::Good(..)
                if look.write_gen != self.settings_write_gen.load(Ordering::Acquire) =>
            {
                if !self.settings_reload_pending {
                    self.settings_reload_pending =
                        self.read_settings_off_thread(Event::SettingsLoaded);
                }
            }
            SettingsFound::Good(new, text) => {
                self.apply_reading(*new, text);
                // Leave a fresh look for outstanding changes or failed
                // shortcuts. A local write also changes the generation.
                if self.deferred.is_none()
                    && self.applied.failed_shortcuts.is_empty()
                    && self.wrong_told.is_empty()
                    && !self.not_saved_told
                    && let Some(watcher) = &self.watcher
                {
                    watcher
                        .seen
                        .applied(look.order, look.write_gen, &self.settings_text);
                }
            }
            // The broken file was taken away: as with no file from the start.
            SettingsFound::Missing if self.settings_unreadable => {
                self.apply_reading(SettingsRead::default(), Arc::default());
            }
            SettingsFound::Missing => {
                self.open_with.apply(Some(false));
                self.settings.general.open_with = false;
                if let Some(waiting) = self.deferred.as_mut() {
                    waiting.general.open_with = false;
                }
            }
            SettingsFound::Failed => self.settings_failed(),
        }
        self.retry_failed_keys();
    }

    /// Reads the settings file on a thread of its own; it comes back as `event`. Whether the
    /// thread started.
    fn read_settings_off_thread(&self, event: fn(SettingsLook) -> Event) -> bool {
        let reloader = self.settings_reloader();
        let mb = self.mailbox.clone();
        std::thread::Builder::new()
            .name("snip-settings-reload".into())
            .spawn(move || {
                if let Some(look) = reloader.load(None) {
                    mb.send(event(look));
                }
            })
            .is_ok()
    }

    /// The settings file is there and could not be read. An editor may be writing it, so it
    /// is read once more a second after the last such read, and the user hears of it only
    /// if it still cannot be ([`App::tell_unreadable`]). Nothing more once they were told.
    fn settings_failed(&mut self) {
        self.open_with.apply(None);
        if self.unreadable_told {
            return;
        }
        self.settings_failing = true;
        if !self.set_timer(SETTINGS_TIMER, SETTINGS_SECOND_LOOK) {
            warn!("settings: cannot set the timer to read the file again");
        }
    }

    /// [`SETTINGS_TIMER`] ran out: the second look, off this thread.
    fn on_settings_timer(&mut self) {
        self.kill_timer(SETTINGS_TIMER);
        if !self.read_settings_off_thread(Event::SettingsRechecked) {
            warn!("settings: cannot start the thread that reads the file again");
        }
    }

    fn reload_settings(&mut self) {
        // Core's own choices still on their way would read back as undone.
        self.settings_writer.flush();
        let order = self.settings_looks.fetch_add(1, Ordering::AcqRel);
        let text = match std::fs::read_to_string(&self.settings_path) {
            Ok(text) => text,
            Err(e) => {
                warn!("settings: cannot read the file ({e}); the last good settings stay");
                if matches!(SettingsFound::error(&e), SettingsFound::Missing) {
                    self.apply_reloaded_settings(SettingsLook {
                        write_gen: self.settings_write_gen.load(Ordering::Acquire),
                        order,
                        found: SettingsFound::Missing,
                    });
                } else if self.settings_retries < SETTINGS_RETRIES {
                    self.settings_retries += 1;
                    let mb = self.mailbox.clone();
                    let _ = std::thread::Builder::new()
                        .name("snip-settings-retry".into())
                        .spawn(move || {
                            std::thread::sleep(SETTINGS_RETRY_GAP);
                            mb.send(Event::SettingsRetry);
                        });
                } else if self.settings_unreadable {
                    self.tell_unreadable();
                } else {
                    self.settings_failed();
                }
                return;
            }
        };
        self.settings_look = order;
        match snip_settings::read(&text) {
            Ok(new) => self.apply_reading(new, text.into()),
            Err(e) => {
                warn!(
                    problem = settings_problem(&e),
                    "settings: the last good settings stay"
                );
                self.settings_failed();
            }
        }
    }

    /// The settings file read again: applied ([`App::apply`]), a wrong value left as it is in
    /// use and named to the user once, a choice the file did not take kept
    /// ([`snip_settings::Writer::keeping`]). The first good file after one that could not be
    /// read at the start also brings what waited for it ([`App::apply_now`]).
    fn apply_reading(&mut self, reading: SettingsRead, text: Arc<str>) {
        self.tell_wrong(&reading.wrong);
        self.open_with
            .apply(Some(reading.settings.general.open_with));
        self.keep_reading(reading, text);
    }

    /// Apply the values separately from reporting problems. At startup
    /// the session lock is not yet known, so warnings must wait.
    fn keep_reading(&mut self, reading: SettingsRead, text: Arc<str>) {
        self.unreadable_told = false;
        self.not_saved_told = self.not_saved_told && self.settings_text == text;
        self.settings_text = text;
        if std::mem::take(&mut self.settings_failing) {
            self.kill_timer(SETTINGS_TIMER);
        }
        let chosen = std::mem::take(&mut self.pause_chosen);
        if !self.settings_read && !chosen {
            // Not written back: the file is not known to be readable yet.
            self.set_paused(reading.settings.general.paused);
            self.pause_chosen = false;
        }
        self.settings_read = true;
        if chosen {
            // Chosen while the file could not be written.
            self.write_paused();
        }
        self.frame_memory.observe(reading.frame_style());
        let said = reading.last_tool();
        let (before, wrote) = std::mem::replace(&mut self.tool_said, (said, None));
        let edited = said.is_some() && said != before && said != wrote;
        let new = self.settings_writer.keeping(reading, &self.settings);
        let tool = new.screenshots.last_tool;
        if edited || tool != self.settings.screenshots.last_tool {
            // Edited in the file: an older choice still to be written is not.
            self.tools.set_last(tool);
            self.stop_tool_timer();
            if self.frame_memory.dirty {
                self.restart_tool_timer();
            }
            self.remember(|s| s.screenshots.last_tool = tool);
        }
        self.apply(new);
    }

    /// Tells the user which values of the settings file are wrong, once while the same ones
    /// are.
    fn tell_wrong(&mut self, wrong: &[String]) {
        if self.wrong_told == wrong {
            return;
        }
        self.wrong_told = wrong.to_vec();
        let Some(first) = wrong.first() else {
            return;
        };
        warn!(keys = ?wrong, "settings: wrong values; they are not used");
        let line = match wrong.len() {
            1 => format!("Check settings.toml: {first} has a wrong value"),
            n => format!(
                "Check settings.toml: {first} and {} more have wrong values",
                n - 1
            ),
        };
        // Leaked once for each line there can be: a key's name and a count.
        let known = self.wrong_lines.iter().copied().find(|l| *l == line);
        let line = known.unwrap_or_else(|| {
            let line: &'static str = Box::leak(line.into_boxed_str());
            self.wrong_lines.push(line);
            line
        });
        self.problem_toast(line);
    }

    /// Tells the user that the settings file cannot be read, once until it can be again.
    fn tell_unreadable(&mut self) {
        if !std::mem::replace(&mut self.unreadable_told, true) {
            self.problem_toast(if self.settings_unreadable {
                SETTINGS_UNREADABLE
            } else {
                SETTINGS_STAY
            });
        }
    }

    /// Tells the user that the settings file did not take a choice, once until it changes.
    /// The choice stays in use, and is not written any more: a later edit of the file
    /// counts.
    fn tell_not_saved(&mut self) {
        if !std::mem::replace(&mut self.not_saved_told, true) {
            self.held.settings_not_saved = self.locked == Some(true);
            if !self.held.settings_not_saved {
                self.problem_toast(SETTINGS_NOT_SAVED);
            }
        }
    }

    pub(crate) fn open_with_failed(&mut self) {
        if self.open_with.status(false) == snip_ipc::OpenWithState::Failed
            && !self.capture_in_progress()
        {
            self.problem_toast("Couldn’t update Open with. Try again in Settings");
        }
    }

    fn problem_toast(&mut self, line: &'static str) {
        let area = self.toast_area();
        self.show_toast(area, ToastSays::Say(snip_render::ToastKind::Problem, line));
    }

    /// Applies `new`, the settings file read again; only what changed is touched. Keys are
    /// registered again only where their binding or switch changed; a key another program
    /// holds is left out and reported, the others apply. While a capture is under way
    /// ([`App::capture_in_progress`]) nothing is touched but `[text] pen_hides_words`: the
    /// settings are kept and applied when it ends, and the report says `deferred`.
    pub(crate) fn apply(&mut self, mut new: Settings) -> Applied {
        // Once done, first run stays done while Core runs: a file written again without the
        // key (by hand, by a test harness) changes nothing.
        if self.first_run_done {
            new.general.first_run_done = true;
        }
        // Pause is Core's own state, written by Pause and Resume: the file's key only says
        // how Core starts, so a file written again without it changes nothing.
        new.general.paused = self.paused;
        // What stays out of copied text changes in the editors at once, also during a
        // recording: a capture has nothing to do with it.
        let pen_hides = new.text.pen_hides_words;
        if self.settings.text.pen_hides_words != pen_hides {
            self.settings.text.pen_hides_words = pen_hides;
            for e in &self.editors {
                e.set_pen_hides(pen_hides);
            }
        }
        if self.capture_in_progress() {
            // Settings the same as in use replace any that waited: the change was undone.
            // The first good file counts whatever it says ([`App::apply_now`]).
            let waits = new != self.settings || self.settings_unreadable;
            self.deferred = waits.then_some(new);
            self.applied.deferred = waits;
            if waits {
                info!("settings: a capture is under way; the changes wait for its end");
            }
            return self.applied.clone();
        }
        self.deferred = None;
        self.applied.deferred = false;
        self.apply_now(new);
        self.applied.clone()
    }

    fn apply_now(&mut self, new: Settings) {
        // The first good file since the start: Windows' settings follow it from now on.
        let first_good = std::mem::take(&mut self.settings_unreadable);
        if first_good {
            info!("settings: the file can be read now");
        } else if new == self.settings {
            return;
        }
        let old = std::mem::replace(&mut self.settings, new);
        // "Done" on the first-run page: the keys and the Windows settings, at once.
        let done_now = !self.first_run_done && self.settings.general.first_run_done;
        if done_now {
            self.first_run_done = true;
            info!("first run done: Facet takes its keys");
        }
        let (a, b) = (&old.screenshots, &self.settings.screenshots);
        if a.mode != b.mode || a.quick_markup != b.quick_markup {
            self.remembered = None;
        }
        self.tools.set_setting(b.start_tool);
        if done_now
            || old.shortcuts != self.settings.shortcuts
            || old.text.enabled != self.settings.text.enabled
            || old.recording.enabled != self.settings.recording.enabled
            || old.screenshots.pins != self.settings.screenshots.pins
        {
            self.install_keys();
        }
        let pins = self.settings.screenshots.pins;
        if old.screenshots.pins != pins {
            // Off: the pins open close, each with its fade.
            if !pins {
                self.close_all_pins();
            }
            for e in &self.editors {
                e.set_pins(pins);
            }
        }
        if old.general.tray_icon != self.settings.general.tray_icon {
            self.sync_tray();
        }
        let auto_copy = self.settings.screenshots.auto_copy_edits;
        if old.screenshots.auto_copy_edits != auto_copy {
            for e in &self.editors {
                e.set_auto_copy(auto_copy);
            }
        }
        let (a, b) = (&old.screenshots, &self.settings.screenshots);
        let picker = (b.picker_copy_on_click, b.picker_copy_format);
        if (a.picker_copy_on_click, a.picker_copy_format) != picker {
            for e in &self.editors {
                e.set_picker_options(picker.0, picker.1);
            }
        }
        self.start_zones();
        let (a, b) = (&old.shortcuts, &self.settings.shortcuts);
        let always_changed = a.always_win_shift_s != b.always_win_shift_s;
        let system_changed = always_changed
            || a.take_print_screen != b.take_print_screen
            || old.general.start_at_sign_in != self.settings.general.start_at_sign_in
            || old.screenshots.notification != self.settings.screenshots.notification;
        if done_now || system_changed || first_good {
            let always = self.apply_system();
            // The first-run page's offer, left at Yes, asks the user's step as the switch does.
            if always_changed || (done_now && self.settings.shortcuts.always_win_shift_s) {
                self.show_user_step(always);
            }
        }
        self.sync_clipboard_listener();
        // Last, once the keys are in place: a test that waits for this line may press them.
        info!("settings: changes applied");
    }

    /// Starts the workers of Rectangle mode's zones once, at launch or when the setting is
    /// turned on, so no capture pays for their threads, COM or the UI Automation client.
    fn start_zones(&mut self) {
        if self.settings.screenshots.rectangle_zones == RectangleZones::Off {
            return;
        }
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        if overlay.has_zone_source() {
            return;
        }
        match snip_capture::ZoneSource::start() {
            Ok(source) => overlay.set_zone_source(Box::new(source)),
            Err(e) => warn!("zones: cannot start the workers: {e}"),
        }
    }

    /// Makes the tray icon match `general.tray_icon`: made when it is on and there is none,
    /// removed when it is off. A failure is logged; the icon is then missing until the
    /// switch changes again.
    fn sync_tray(&mut self) {
        if !self.settings.general.tray_icon {
            if self.tray.take().is_some() {
                info!("tray: icon removed");
            }
            return;
        }
        if self.tray.is_some() {
            return;
        }
        let mb = self.mailbox.clone();
        let made = (self.tray_factory)(
            self.paused,
            Box::new(move |command| mb.send(Event::Tray(command))),
        );
        match made {
            Ok(icon) => {
                info!("tray: listening for the taskbar");
                self.tray = Some(icon);
                self.prepare_tray_menu();
            }
            Err(e) => warn!("tray: cannot add the icon: {e}"),
        }
    }

    /// Makes the tray menu's window ahead of its first opening, while there is a tray
    /// icon and a renderer, so it opens at once. A failure only loses the head start.
    fn prepare_tray_menu(&mut self) {
        if self.tray.is_none() {
            return;
        }
        let Some(overlay) = self.overlay.as_ref() else {
            return;
        };
        let t = Instant::now();
        match TrayMenuWindow::prepare(&overlay.renderer(), &self.tray_menu_slot, &self.settings) {
            Ok(()) => info!(ms = ms_since(t), "tray menu: window made"),
            Err(e) => warn!("tray menu: cannot prepare its window: {e}"),
        }
    }

    /// Opens snip's menu for a right click at `at` on the tray icon at `icon`.
    fn open_tray_menu(&mut self, at: Point, icon: Option<Rect>) {
        // A menu still showing leaves under the new one ([`TrayMenuWindow::over`]).
        let old = self.tray_menu.take();
        let Some(overlay) = self.overlay.as_mut() else {
            return;
        };
        if let Err(e) = overlay.device() {
            warn!("tray menu: the renderer is lost: {e}");
            return;
        }
        let mb = self.mailbox.clone();
        let mut content = crate::tray_menu::menu_content(&self.settings, self.paused);
        // The pin rows only while Pin to screen is on; Pin from clipboard only while the
        // clipboard holds a picture, asked as the menu opens.
        if self.settings.screenshots.pins {
            content.pin_clipboard = snip_win::clipboard_has_picture();
            content.pins = self.pins.count();
            content.click_through = self.pins.click_through_count();
            content.restore = self.pins.can_restore();
            content.hidden_pins = self.pins.hidden_count();
        }
        let opened = TrayMenuWindow::open(
            &overlay.renderer(),
            &self.tray_menu_slot,
            at,
            icon,
            content,
            move |item, _| {
                fn call(mb: &Mailbox, f: impl FnOnce(&mut App) + Send + 'static) {
                    mb.send(Event::Call(Box::new(f)));
                }
                let command = match item {
                    TrayItem::Shortcuts => TrayCommand::PauseToggle,
                    TrayItem::NewScreenshot => TrayCommand::New,
                    TrayItem::NewRecording => TrayCommand::Record,
                    TrayItem::TextExtractor => TrayCommand::TextExtractor,
                    TrayItem::OpenFacet => TrayCommand::Home,
                    TrayItem::Settings => TrayCommand::Settings,
                    TrayItem::Quit => TrayCommand::Quit,
                    TrayItem::ClosePins => return call(&mb, App::close_all_pins),
                    TrayItem::EndClickThrough => {
                        return call(&mb, |app| {
                            app.pins.end_click_through();
                        });
                    }
                    TrayItem::RestorePin => return call(&mb, App::restore_pin),
                    TrayItem::PinClipboard => {
                        return call(&mb, |app| {
                            app.pin_clipboard();
                        });
                    }
                    TrayItem::HidePins => return call(&mb, App::hide_pins),
                    TrayItem::ShowPins => return call(&mb, App::show_pins),
                    // The pin menu's rows: never in the tray menu.
                    _ => return,
                };
                mb.send(Event::TrayMenu(command));
            },
        );
        match opened {
            Ok(menu) => {
                if let Some(old) = old {
                    menu.over(old);
                }
                self.tray_menu = Some(menu);
                // Open Facet and Settings are a click away: the windows helper starts now
                // if it does not run, so it is ready by then (it leaves by itself if not).
                self.open_ui(UiWindow::Warm);
                self.ui_warmed = true;
            }
            Err(e) => warn!("tray menu: cannot open: {e}"),
        }
    }

    /// A capture picked in the tray menu: the menu (hidden as the row was picked) and a
    /// toast still showing go, and the compositor shows the desktop without them before the
    /// freeze, as [`Overlay::end_exit`] does for the overlay; Desktop Duplication returns the
    /// desktop as last composed, which would still hold the menu.
    /// Keys never come this way, so their path waits for no composition.
    fn clear_for_menu_capture(&mut self) {
        self.tray_menu = None;
        self.waiting.interrupt_warning();
        self.toast = None;
        self.waiting.toast = None;
        // SAFETY: plain call. On failure the freeze may only show the menu's last frame.
        let _ = unsafe { DwmFlush() };
    }

    /// A click or a menu choice of the tray icon. Each does what the command line or the
    /// pipe's request of the same meaning does.
    fn on_tray(&mut self, command: TrayCommand) {
        match command {
            TrayCommand::New => self.on_command(Command::Capture {
                mode: None,
                delay: None,
            }),
            TrayCommand::Record => self.on_command(Command::Record { mode: None }),
            TrayCommand::TextExtractor => {
                self.open_text_extractor();
            }
            TrayCommand::PauseToggle => self.set_paused(!self.paused),
            TrayCommand::Home => self.on_command(Command::Window(UiWindow::Home)),
            TrayCommand::Settings => self.on_command(Command::Window(UiWindow::Settings)),
            TrayCommand::Quit => self.on_command(Command::Quit),
            TrayCommand::Menu { at, icon } => self.open_tray_menu(at, icon),
        }
    }

    fn set_paused(&mut self, paused: bool) {
        if self.paused == paused {
            return;
        }
        self.paused = paused;
        self.pause_chosen |= !self.settings_read;
        info!(paused, "pause");
        // Remembered in the settings file (`[general] paused`), so it outlasts a restart.
        self.remember(|s| s.general.paused = paused);
        // Not while it cannot be read: its first good reading writes it.
        if self.settings_read {
            self.write_paused();
        }
        if let Some(tray) = self.tray.as_mut() {
            tray.set_paused(paused);
        }
        if let Some(menu) = &self.tray_menu {
            menu.set_paused(paused);
        }
        if paused {
            self.keys = Keys::default();
            self.drop_warm(DropReason::Unused);
            self.routing.reset();
            self.applied.failed_shortcuts.clear();
        } else {
            self.install_keys();
        }
        self.apply_system();
        self.sync_clipboard_listener();
    }

    /// Writes the pause into the settings file (`[general] paused`).
    fn write_paused(&self) {
        let paused = self.paused;
        self.write_setting(
            "general",
            "paused",
            if paused { "true" } else { "false" },
            move |s| s.general.paused == paused,
        );
    }

    /// Makes the Windows settings match the settings file and the pause state. Returns where
    /// the "always" switch stands when its registration was touched. Pausing leaves that
    /// registration alone: a link that arrives while paused is dropped like a key. Nothing
    /// until first run is done, nor while the settings file could not be read since the start:
    /// what the user chose is not known.
    fn apply_system(&mut self) -> Option<AlwaysStatus> {
        if !self.first_run_done || self.settings_unreadable {
            return None;
        }
        self.system
            .borrow_mut()
            .apply_choices(&self.settings, self.paused)
    }

    // ---------- Keys ----------

    /// Makes the keys match the settings: the keyboard hook installed again only when its
    /// bindings changed, and each hotkey registered again only when its own binding did.
    /// Nothing while paused, without keys, or until first run is done.
    fn install_keys(&mut self) {
        if !self.use_keys || self.paused || !self.first_run_done {
            return;
        }
        let (hooked, registered) = key_bindings(
            &self.settings.shortcuts,
            self.settings.text.enabled,
            self.settings.recording.enabled,
            self.settings.screenshots.pins,
        );
        if hooked != self.keys.hooked {
            // Release extras moving to the hook before its thread tries to
            // register them for an administrator window already in front.
            self.keys
                .hotkeys
                .retain(|h| registered.contains(&(h.shortcut, h.trigger)));
            self.install_hook(hooked);
            // A new hook starts with routing off (Esc-only too): set it again if an overlay
            // or a countdown needs it.
            self.routing.reset();
            self.sync_key_routing();
        }
        self.register_hotkeys(registered);
        self.applied.failed_shortcuts = self.keys.failed();
    }

    /// Replaces the keyboard hook with one for `hooked`; none when it is empty.
    fn install_hook(&mut self, hooked: Bindings) {
        self.keys.drop_hook();
        self.drop_warm(DropReason::Unused);
        if hooked.is_empty() {
            return;
        }
        self.hook_with(hooked);
    }

    /// Installs a keyboard hook for `hooked` (none: routing only) and its watchdog.
    fn hook_with(&mut self, hooked: Bindings) {
        self.key_registrations += 1;
        match KeyboardHook::install_with_delay(
            hooked.clone(),
            Arc::clone(&self.delay_pending),
            hook_sink(self.mailbox.clone()),
        ) {
            Ok(hook) => {
                self.keys.hooked = hooked;
                let routing = hook.key_routing();
                routing.refresh_window_key();
                self.keys.routing = Some(routing);
                let hook = Arc::new(Mutex::new(hook));
                let watched = Arc::clone(&hook);
                self.keys.watchdog = Some(Watchdog::start(Arc::clone(&hook), move || {
                    let alive = watched
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .is_alive();
                    info!(alive, "keyboard hook re-installed");
                }));
                self.keys.hook = Some(hook);
            }
            Err(e) => error!("keyboard hook: cannot install: {e}"),
        }
    }

    /// Makes the registered hotkeys `wanted`: a binding already there stays as it is (also
    /// one another program holds); the ones no longer wanted are let go first, so a key
    /// moved to another binding is free; then the new ones are registered, each on its own.
    /// A combination another program holds is left out and logged.
    fn register_hotkeys(&mut self, wanted: Bindings) {
        let (mut kept, gone): (Vec<HotKey>, Vec<HotKey>) = std::mem::take(&mut self.keys.hotkeys)
            .into_iter()
            .partition(|h| wanted.contains(&(h.shortcut, h.trigger)));
        drop(gone);
        let mut hotkeys = Vec::with_capacity(wanted.len());
        for (shortcut, trigger) in wanted {
            let same = |h: &HotKey| h.shortcut == shortcut && h.trigger == trigger;
            if let Some(i) = kept.iter().position(same) {
                hotkeys.push(kept.swap_remove(i));
                continue;
            }
            self.key_registrations += 1;
            let mb = self.mailbox.clone();
            let binding = vec![(shortcut, trigger)];
            let held = HotKeys::register(binding, move |t| mb.send(Event::Trigger(t, None))).ok();
            if held.is_none() {
                warn!("hotkey {shortcut} is taken by another program");
            }
            hotkeys.push(HotKey {
                shortcut,
                trigger,
                held,
            });
        }
        self.keys.hotkeys = hotkeys;
    }
}

/// Which of the overlay's remembered choices differ from the settings file's: the mode,
/// then the Quick markup switch.
fn changed_choices(s: &Screenshots, mode: ModeName, quick_markup: bool) -> (bool, bool) {
    (s.mode != mode, s.quick_markup != quick_markup)
}

/// The capture bar's Snip and Record switch for the capture `start` opens: offered while
/// recording is on (`recording.enabled`, read at each capture, so a change made
/// while Core runs shows at the next one), on its Record side for a Record trigger.
fn offer_video(overlay: &mut Overlay, settings: &Settings, start: Start) {
    overlay.set_video(
        settings.recording.enabled,
        matches!(start, Start::Record(_)),
    );
    overlay.set_record_countdown(settings.recording.countdown);
    let r = &settings.recording;
    overlay.set_record_sound(r.system_sound, r.microphone);
}

/// Direct2D's largest bitmap side on feature level 10 and up.
const MAX_BITMAP_SIDE: u32 = 16_384;

/// Send prepared output to the worker. Only ordinary pictures can go directly
/// to the pin manager with their original image and drawing.
pub(crate) fn dispatch_editor_pin(
    window: &Editor,
    submit: impl FnOnce(SaveInput, Rect, bool),
) -> Option<crate::PinSource> {
    let Some(src) = window.pin_source() else {
        window.say_pin_failed();
        return None;
    };
    let Some(input) = src.framed else {
        return Some(src);
    };
    // Spotlight and cached frames already have their final pixels. Only a
    // frame still awaiting composition needs a layout to determine its size.
    let size = match &input {
        SaveInput::Ready(pixels) => Some(pixels.size),
        SaveInput::Framed(_) => src.drawing.frame_layout().map(|layout| layout.size()),
        SaveInput::Rows(_) => None,
    };
    let Some(size) = size else {
        window.say_pin_failed();
        return None;
    };
    submit(input, src.shown, size.w.max(size.h) > MAX_BITMAP_SIDE);
    None
}

pub(crate) fn framed_pin_pixels(input: SaveInput, fitted: bool) -> Option<Arc<Bitmap>> {
    match input {
        SaveInput::Framed(plan) => plan.pin(MAX_BITMAP_SIDE),
        SaveInput::Ready(pixels) if fitted => Some(Arc::new(fit_bitmap_side_of(&pixels))),
        SaveInput::Ready(pixels) => Some(pixels),
        SaveInput::Rows(_) => None,
    }
}

/// `b`, scaled down to fit [`MAX_BITMAP_SIDE`] each way (keeping its shape) when it is
/// larger, so the graphics card can hold it: a clipboard picture may be any size. Slow on
/// such a picture: call it off the UI thread.
fn fit_bitmap_side(b: Bitmap) -> Bitmap {
    if b.size.w <= MAX_BITMAP_SIDE && b.size.h <= MAX_BITMAP_SIDE {
        return b;
    }
    let fitted = fit_bitmap_side_of(&b);
    info!(
        w = fitted.size.w,
        h = fitted.size.h,
        "pin: clipboard picture scaled down to fit the graphics card"
    );
    fitted
}

/// [`fit_bitmap_side`] of a picture shared with its owner: scaled down when it is larger,
/// else copied. Slow on such a picture: call it off the UI thread.
fn fit_bitmap_side_of(b: &Bitmap) -> Bitmap {
    if b.size.w <= MAX_BITMAP_SIDE && b.size.h <= MAX_BITMAP_SIDE {
        return b.clone();
    }
    let max = snip_geometry::Size {
        w: MAX_BITMAP_SIDE,
        h: MAX_BITMAP_SIDE,
    };
    snip_render::thumbnail(b, max)
}

fn pin_monitor(pointer: Point) -> (Rect, u32) {
    snip_win::monitors()
        .ok()
        .map(|l| {
            let m = l.nearest(pointer);
            (m.bounds, m.scale_percent)
        })
        .unwrap_or((
            Rect {
                left: pointer.x,
                top: pointer.y,
                right: pointer.x + 1,
                bottom: pointer.y + 1,
            },
            100,
        ))
}

fn pin_work_area(monitor: Rect) -> Rect {
    snip_render::window::transient::work_area_for(monitor)
        .ok()
        .and_then(|(work, _)| work.intersect(&monitor))
        .unwrap_or(monitor)
}

/// How much of a monitor's work area a picture pinned from the clipboard may take, each way.
const CLIPBOARD_PIN_FIT: f64 = 0.8;

/// Where a picture of `size` pixels pinned from the clipboard goes on a monitor with work
/// area `work` at `scale_percent`: its window's top-left corner, centred, and its zoom, 1.0
/// (100 %) or less so it fits [`CLIPBOARD_PIN_FIT`] of the work area each way, never under
/// the picture's least ([`snip_geometry::pin_min_zoom`]), which the wheel keeps too.
fn clipboard_pin_place(size: snip_geometry::Size, work: Rect, scale_percent: u32) -> (Point, f32) {
    let room =
        |work: u32, picture: u32| CLIPBOARD_PIN_FIT * f64::from(work) / f64::from(picture.max(1));
    let fit = room(work.width(), size.w).min(room(work.height(), size.h));
    let least = snip_geometry::pin_min_zoom(size, scale_percent);
    let zoom = (fit.min(1.0) as f32).max(least);
    let shown = snip_geometry::pin_size(size, zoom);
    let at = Point {
        x: work.left + (work.width() as i32 - shown.w as i32) / 2,
        y: work.top + (work.height() as i32 - shown.h as i32) / 2,
    };
    (at, zoom)
}

/// Key bindings, each with what it starts.
type Bindings = Vec<(Shortcut, Trigger)>;

/// The bindings for the keyboard hook and for registered hotkeys, in that order.
///
/// Plain PrtScn opens the overlay ([`Trigger::Screenshot`]), as Windows and Snipping Tool
/// do, or with `print_screen_full_screen` on takes the whole screen at once
/// ([`Trigger::FullScreenNow`]); the screenshot key (Win+Shift+S) and the user's extra key
/// open the overlay, also when the extra key is on PrtScn with modifiers.
///
/// The Text extractor's key (Win+Shift+T) is taken only with text recognition on (`text`,
/// `[text] enabled`) and its own takeover switch: otherwise Windows and other programs get
/// it.
///
/// The colour picker's key (Win+Shift+C) is taken with its own takeover switch, as the
/// Text extractor's.
///
/// The key of "Pin from clipboard" has no default: it is taken only once the user sets one,
/// with its own takeover switch (off by default), and only while Pin to screen is on
/// (`pins`, `[screenshots] pins`).
///
/// The recording keys (Win+Shift+R with its takeover switch, and the extra recording key)
/// are bound only while recording is on (`record`, `recording.enabled`):
/// otherwise Windows keeps Win+Shift+R, and no failed shortcut names the hidden recording
/// rows. A change made during a recording waits for its end, as every setting does, so the
/// key that stops it stays bound until then.
///
/// Every binding on PrtScn goes to the hook, plain PrtScn included: a hotkey on
/// `VK_SNAPSHOT` with no modifiers fired for Alt+PrtScn and Win+PrtScn too, and a fired
/// hotkey keeps the key from Windows. The hook's [`snip_win::KeyMachine`] matches the
/// modifiers held at the key-down exactly and passes unbound combinations on to
/// Windows and other apps.
fn key_bindings(
    s: &snip_settings::Shortcuts,
    text: bool,
    record: bool,
    pins: bool,
) -> (Bindings, Bindings) {
    let mut hooked = Vec::new();
    if s.take_screenshot_key {
        hooked.push((s.screenshot, Trigger::Screenshot));
    }
    if s.take_record_key && record {
        hooked.push((s.record, Trigger::Record));
    }
    if s.take_text_key && text {
        hooked.push((s.text_extractor, Trigger::TextExtractor));
    }
    if s.take_picker_key {
        hooked.push((s.color_picker, Trigger::ColorPicker));
    }
    if let Some(key) = s.pin_clipboard.filter(|_| s.take_pin_clipboard_key && pins) {
        hooked.push((key, Trigger::PinClipboard));
    }
    if s.take_print_screen {
        let prt_scn = Shortcut {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: snip_settings::Key::PrintScreen,
        };
        let trigger = if s.print_screen_full_screen {
            Trigger::FullScreenNow
        } else {
            Trigger::Screenshot
        };
        hooked.push((prt_scn, trigger));
    }
    let mut registered = Vec::new();
    let extra_record = s.extra_record.filter(|_| record);
    for (k, t) in [
        (s.extra_screenshot, Trigger::Screenshot),
        (extra_record, Trigger::Record),
    ] {
        match k {
            Some(k) if k.key == snip_settings::Key::PrintScreen => hooked.push((k, t)),
            // Over an administrator window a permanent registration would
            // otherwise pre-empt the earlier binding on the keyboard thread.
            Some(k) if hooked.iter().any(|(s, _)| *s == k) => {}
            Some(k) => registered.push((k, t)),
            None => {}
        }
    }
    // The hook takes the first match. An extra shortcut saved before window
    // capture was added must keep its action on Alt+PrtScn.
    if s.take_window_key {
        let alt_prt_scn = Shortcut {
            ctrl: false,
            alt: true,
            shift: false,
            win: false,
            key: snip_settings::Key::PrintScreen,
        };
        hooked.push((alt_prt_scn, Trigger::WindowNow));
    }
    (hooked, registered)
}

impl Drop for App {
    fn drop(&mut self) {
        self.shutdown();
        self.overlay = None;
        // SAFETY: our own window, on this thread; its pointer-free procedure needs no state.
        // Unregistering a window that never registered fails harmlessly.
        let _ = unsafe { WTSUnRegisterSessionNotification(self.hwnd) };
        if let Some(h) = self.display_notify.take() {
            // SAFETY: the handle `RegisterPowerSettingNotification` gave, unregistered once.
            let _ = unsafe { UnregisterPowerSettingNotification(h) };
        }
        // SAFETY: as above.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn settings_problem(error: &snip_settings::SettingsError) -> &'static str {
    match error {
        snip_settings::SettingsError::Syntax { .. } => "syntax",
        snip_settings::SettingsError::Invalid { .. } => "invalid",
    }
}

/// Logs how each monitor of an instant capture (no overlay) was frozen, as the overlay's
/// `overlay freeze` lines do: the method, what Desktop Duplication said about the pointer,
/// and whether its picture was left for another method's because it held the pointer; and
/// where the freeze spent its time, as [`log_freeze_timing`] does.
fn log_freeze_notes(frozen: &Frozen) {
    let ms = |d: Option<Duration>| d.map(snip_capture::ms);
    for (index, note) in frozen.notes().iter().enumerate() {
        let pointer = note.duplication_pointer;
        let t = note.timing;
        info!(
            monitor = index,
            method = ?note.method,
            dda_pointer_updated = pointer.map(|p| p.updated),
            dda_pointer_separate = pointer.map(|p| p.separate),
            pointer_drawn_here = pointer.map(|p| p.drawn_here),
            pointer_in_picture = note.pointer_in_picture,
            pointer_avoided = note.pointer_avoided,
            clean_ms = note.clean.ms(),
            replaced = note.clean.ms().is_some(),
            warm = t.warm,
            warm_failed = t.warm_failed,
            session_ms = ms(t.session),
            first_frame_ms = ms(t.first_frame),
            copy_ms = ms(t.copy),
            hdr = t.hdr,
            graphics_capture_ms = ms(t.graphics_capture),
            screen_copy_ms = ms(t.screen_copy),
            total_ms = snip_capture::ms(t.total),
            "instant freeze"
        );
    }
}

/// Logs where one monitor's freeze for the overlay spent its time, beside its
/// `overlay freeze` line (logged by the overlay as it shows): with `warm`, the Desktop
/// Duplication session was made ahead and `session_ms` is absent; `first_frame_ms` is the
/// wait for its first frame with a desktop image, `copy_ms` the copy out of it (with `hdr`,
/// the conversion of its half-float picture).
fn log_freeze_timing(monitor: usize, t: FreezeTiming) {
    let ms = |d: Option<Duration>| d.map(snip_capture::ms);
    info!(
        monitor,
        warm = t.warm,
        warm_failed = t.warm_failed,
        session_ms = ms(t.session),
        first_frame_ms = ms(t.first_frame),
        copy_ms = ms(t.copy),
        picture_ahead = t.picture_ahead,
        hdr = t.hdr,
        graphics_capture_ms = ms(t.graphics_capture),
        screen_copy_ms = ms(t.screen_copy),
        total_ms = snip_capture::ms(t.total),
        "overlay freeze timing"
    );
}

/// Freezes the screen for the current layout, rebuilding the overlay first when the
/// layout changed; once more with a fresh layout when a monitor went away meanwhile. `warm`,
/// the Desktop Duplication sessions made ahead, goes to the first try.
fn freeze_now(
    overlay: &mut Overlay,
    freeze: &mut FreezeFn,
    mut warm: Option<WarmDuplication>,
    options: FreezeOptions,
) -> Result<Frozen, CaptureError> {
    let mut result = Err(CaptureError::NoDisplay);
    for _ in 0..2 {
        let layout = snip_win::monitors()?;
        let device = overlay.device()?;
        result = freeze(&device, &layout, warm.take(), options);
        if !matches!(result, Err(CaptureError::NoDisplay)) {
            break;
        }
    }
    result
}

/// What the user is told when the settings file could not be read at the start.
const SETTINGS_UNREADABLE: &str =
    "Facet can\u{2019}t read settings.toml, so automatic saving is off";

/// What the user is told when it stopped being readable while Core runs.
const SETTINGS_STAY: &str =
    "Facet can\u{2019}t read settings.toml, so your last settings stay in use";

/// What the user is told when it did not take a choice.
const SETTINGS_NOT_SAVED: &str =
    "Facet can\u{2019}t save to settings.toml, so your last choice isn\u{2019}t kept";

/// Last accepted style, independent of whether any editor currently uses it.
/// A delayed echo of our own write cannot overwrite a more recent gesture.
struct FrameMemory {
    style: snip_settings::frame::Style,
    observed: Option<snip_settings::frame::Style>,
    written: Option<snip_settings::frame::Style>,
    dirty: bool,
}

impl FrameMemory {
    fn new(observed: Option<snip_settings::frame::Style>) -> Self {
        Self {
            style: observed.unwrap_or_default(),
            observed,
            written: None,
            dirty: false,
        }
    }

    fn choose(&mut self, style: snip_settings::frame::Style) -> bool {
        if style == self.style {
            return false;
        }
        self.style = style;
        self.dirty = true;
        true
    }

    fn take_edit(&mut self) -> Option<snip_settings::Edit> {
        if !self.dirty {
            return None;
        }
        let edit = self.style.edit()?;
        self.written = Some(self.style);
        self.dirty = false;
        Some(edit)
    }

    fn observe(&mut self, said: Option<snip_settings::frame::Style>) {
        if let Some(style) = said {
            if Some(style) == self.written {
                self.written = None;
            } else if self.observed != said {
                *self = Self::new(said);
            }
            self.observed = said;
        }
    }
}

#[cfg(test)]
#[test]
fn frame_memory_coalesces_edits_and_respects_a_new_file_choice() {
    use snip_settings::frame::{Look, Style};
    let mut m = FrameMemory::new(None);
    let mut style = Style {
        look: Look::Wallpaper,
        ..Style::default()
    };
    assert!(m.take_edit().is_none());
    assert!(m.choose(style));
    assert!(m.take_edit().is_some());
    let echo = style;
    style.blur = 7;
    assert!(m.choose(style));
    m.observe(Some(echo));
    m.observe(None);
    assert_eq!(m.style, style);
    assert!(m.take_edit().is_some());
    style.blur = 3;
    assert!(m.choose(style));
    m.observe(Some(Style::default()));
    assert_eq!(m.style, Style::default());
    assert!(m.take_edit().is_none());
}

/// What [`settings_at_start`] found.
struct AtStart {
    baseline: Option<SettingsRead>,
    settings: Settings,
    first_run_done: bool,
    /// The one the file names, if it does.
    last_tool: Option<ToolName>,
    file: StartupFile,
}

/// Keep warnings from the latest usable startup reading until the session
/// lock is known. A file can be edited between the first read and the watch.
#[derive(Default)]
struct StartupFile {
    /// What we parsed, only if no keys were repaired or written at startup.
    loaded: Option<String>,
    wrong: Vec<String>,
    unreadable: Option<Unreadable>,
}

impl StartupFile {
    /// We still read again after registering the watch. Only identical
    /// bytes can skip parsing and applying the same settings a second time.
    fn take_unchanged(&mut self, reread: &mut Option<Arc<str>>) -> Option<Arc<str>> {
        let loaded = self.loaded.take()?;
        reread.take_if(|text| text.as_ref() == loaded)
    }

    fn after_watch(&mut self, reread: Option<Arc<str>>) -> Option<(SettingsRead, Arc<str>)> {
        let text = reread?;
        let read = snip_settings::read(&text).ok()?;
        self.wrong.clone_from(&read.wrong);
        self.unreadable = None;
        Some((read, text))
    }
}

/// Why the settings file could not be read at the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unreadable {
    /// It is no TOML.
    Broken,
    /// Windows did not give it (locked by another program, for example): it may in a moment.
    Refused,
}

/// The settings in use while the file cannot be read: the defaults, but nothing is written
/// to a folder by itself, as the user may have turned that off.
fn unreadable_settings(why: Unreadable) -> AtStart {
    let mut settings = with_first_run_done(Settings::default());
    settings.screenshots.auto_save = false;
    settings.recording.auto_save = false;
    settings.recording.game_always_save = false;
    AtStart {
        baseline: None,
        settings,
        first_run_done: true,
        last_tool: None,
        file: StartupFile {
            unreadable: Some(why),
            ..StartupFile::default()
        },
    }
}

/// The settings Core starts with, and whether first run is done, from the
/// file at `path` as it is now, before anything writes it; `ran_before` tells whether an
/// earlier run left its logs. A missing file gives the defaults, a wrong value its own
/// default, a file that cannot be read [`unreadable_settings`]. Writes
/// `[general] first_run_done`: false on a fresh install (so a key written before "Done",
/// such as the overlay's mode, does not make the file look like an existing install), true
/// once for an existing install whose file lacks it; never into a file that cannot be read
/// or parsed.
fn settings_at_start(path: &Path, ran_before: bool) -> AtStart {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            warn!(
                code = e.raw_os_error(),
                "settings: cannot read file; using the defaults"
            );
            return unreadable_settings(Unreadable::Refused);
        }
    };
    let mut reading = match text.as_deref().map(snip_settings::read) {
        None => SettingsRead::default(),
        Some(Ok(r)) => r,
        Some(Err(e)) => {
            warn!(
                problem = settings_problem(&e),
                "settings: using the defaults"
            );
            return unreadable_settings(Unreadable::Broken);
        }
    };
    let last_tool = reading.last_tool();
    let settings = std::mem::take(&mut reading.settings);
    let wrong = std::mem::take(&mut reading.wrong);
    // The default is false, so true already proves that the file had this
    // key. Only false still needs distinguishing from an absent or bad key.
    let first_run = if settings.general.first_run_done {
        FirstRun::Done
    } else {
        snip_settings::first_run(text.as_deref(), ran_before)
    };
    let loaded = if wrong.is_empty() && matches!(first_run, FirstRun::Done | FirstRun::NotDone) {
        text
    } else {
        None
    };
    let (settings, first_run_done) = match first_run {
        FirstRun::Done => (settings, true),
        FirstRun::NotDone => {
            info!("first run: not done yet; the keys wait for the first-run page");
            (settings, false)
        }
        FirstRun::NoFile => {
            info!("first run: a fresh install; the keys wait for the first-run page");
            let written = write_first_run(path, false);
            (written.unwrap_or(settings), false)
        }
        FirstRun::ExistingInstall => {
            info!("first run: an existing install; first run counts as done");
            let written = write_first_run(path, true);
            (with_first_run_done(written.unwrap_or(settings)), true)
        }
    };
    AtStart {
        baseline: Some(reading),
        settings,
        first_run_done,
        last_tool,
        file: StartupFile {
            loaded,
            wrong,
            unreadable: None,
        },
    }
}

/// `settings` with first run done: the settings in use say so once it is.
fn with_first_run_done(mut settings: Settings) -> Settings {
    settings.general.first_run_done = true;
    settings
}

/// Writes `[general] first_run_done = <done>` into the settings file at `path`, that one
/// line, every other line kept (the shared writer). The settings as written, or `None` (and
/// a log line) when it could not be written.
fn write_first_run(path: &Path, done: bool) -> Option<Settings> {
    let edit = snip_settings::Edit::Set {
        section: "general",
        key: "first_run_done",
        value: if done { "true" } else { "false" }.to_owned(),
    };
    match snip_settings::write_values(path, &[edit], |s| s.general.first_run_done == done) {
        Ok(written) => Some(written),
        Err(e) => {
            warn!("settings: first_run_done not written: {e}");
            None
        }
    }
}

fn extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpg => "jpg",
    }
}

pub(crate) fn local_now() -> LocalTime {
    // SAFETY: plain call.
    let t = unsafe { GetLocalTime() };
    let byte = |v: u16| u8::try_from(v).unwrap_or(0);
    LocalTime {
        year: t.wYear,
        month: byte(t.wMonth),
        day: byte(t.wDay),
        hour: byte(t.wHour),
        minute: byte(t.wMinute),
        second: byte(t.wSecond),
    }
}

/// Opens Explorer on the folder of `file`, with `file` selected. `file` is a clip Core made
/// in the recordings folder ([`snip_ipc::clip_path_allowed`]): no quote can be in it.
fn select_in_explorer(file: &Path) {
    use std::os::windows::process::CommandExt;
    let mut command = std::process::Command::new("explorer.exe");
    command.raw_arg(format!("/select,\"{}\"", file.display()));
    if let Err(e) = spawn_off_thread(command, None, |e| warn!("notification: {e}")) {
        warn!("notification: {e}");
    }
}

/// Check the folder on Explorer's worker too. A missing folder would silently
/// open a different one, and a disconnected share can take seconds to answer.
fn open_folder(
    folder: PathBuf,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<(), String> {
    let mut command = std::process::Command::new("explorer.exe");
    command.arg(&folder);
    spawn_off_thread(command, Some(folder), failed)
}

/// Starts `command` (Explorer, 5 to 30 ms to create the process) on a thread of its own, as
/// [`crate::ui_helper::start_ui_queued`] hands words to the helper, so the click's animation never waits for
/// it; `failed` hears why it did not start, on that thread.
fn spawn_off_thread(
    mut command: std::process::Command,
    folder: Option<PathBuf>,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("explorer-start".into())
        .spawn(move || {
            if folder.is_some_and(|f| !f.is_dir()) {
                failed("the folder is unavailable".into());
            } else if let Err(e) = command.spawn() {
                failed(format!("cannot start Explorer ({e})"));
            }
        })
        .map(|_| ())
        .map_err(|e| format!("cannot start Explorer: no thread ({e})"))
}

fn create_core_window() -> Result<HWND, WinError> {
    let fail =
        |context: &'static str| move |e: windows::core::Error| WinError::new(context, e.code().0);
    // SAFETY: no module name: this program, which is never unloaded.
    let instance = unsafe { GetModuleHandleW(None) }.map_err(fail("GetModuleHandleW"))?;
    let class = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(core_proc),
        hInstance: instance.into(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `class` is complete and its strings are static. A second registration (a
    // second App in one process, in tests) fails harmlessly.
    unsafe { RegisterClassExW(&class) };
    // SAFETY: the class is registered; the strings are static. A top-level window, never
    // shown: message-only windows do not hear that the session ends.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("snip"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .map_err(fail("CreateWindowExW"))?;
    Ok(hwnd)
}

/// Why a recording under way stops on the hidden window's message `msg` with `wparam`,
/// `display` being the session display's state a `PBT_POWERSETTINGCHANGE` carries: the
/// session locks or is disconnected, the PC is going to sleep, or the display turns off
///. A display change is none: the recording goes on, and the
/// helper stops it itself, keeping the file, when its monitor or window is gone.
fn recording_stop_reason(msg: u32, wparam: usize, display: Option<u32>) -> Option<&'static str> {
    match windows_close_reason(msg, wparam, display)? {
        CloseReason::DisplayChanged => None,
        reason => Some(reason.describe()),
    }
}

/// Why an open overlay closes on the hidden window's message `msg` with `wparam`: the user
/// left ([`snip_win::away_reason`]; `display` is the session display's state a
/// `PBT_POWERSETTINGCHANGE` carries), or the display changes. `None` for every other notice,
/// unlock and resume included.
fn windows_close_reason(msg: u32, wparam: usize, display: Option<u32>) -> Option<CloseReason> {
    if msg == WM_DISPLAYCHANGE {
        return Some(CloseReason::DisplayChanged);
    }
    snip_win::away_reason(msg, wparam, display).map(|away| match away {
        snip_win::Away::Locked => CloseReason::SessionLocked,
        snip_win::Away::Disconnected => CloseReason::SessionDisconnected,
        snip_win::Away::Suspending => CloseReason::Suspending,
        snip_win::Away::DisplayOff => CloseReason::DisplayOff,
    })
}

/// Holds the display on, or lets it go, for this thread (Core's UI thread, which outlives
/// every recording): `SetThreadExecutionState` with `ES_CONTINUOUS`, so the state stays
/// until the next call clears it. It does not stop the user turning the display off.
fn keep_display_on(on: bool) {
    let flags = if on {
        ES_CONTINUOUS.0 | ES_DISPLAY_REQUIRED.0
    } else {
        ES_CONTINUOUS.0
    };
    // SAFETY: plain flags, for this thread's own state.
    if unsafe { SetThreadExecutionState(EXECUTION_STATE(flags)) }.0 == 0 {
        warn!(on, "display: SetThreadExecutionState failed");
    }
}

/// The longest the session's end waits for the settings file's writer; a write takes
/// milliseconds.
const SESSION_END_SETTINGS_WAIT: Duration = Duration::from_millis(500);

/// The session ends (WM_ENDSESSION) and Windows may end the process once the message
/// returns: Core's choices still on their way to the settings file are written first,
/// waiting at most [`SESSION_END_SETTINGS_WAIT`]. Whether nothing was left unwritten.
fn flush_settings_for_session_end() -> bool {
    SETTINGS_FLUSH.with(|cell| {
        let Ok(slot) = cell.try_borrow() else {
            return false;
        };
        let all = slot
            .as_ref()
            .is_none_or(|f| f.flush_within(SESSION_END_SETTINGS_WAIT));
        if !all {
            warn!("session end: a setting may not be written in time");
        }
        all
    })
}

/// How long everything done at the session's end may take together. Windows gives a program
/// five seconds to answer WM_ENDSESSION.
const SESSION_END_LIMIT: Duration = Duration::from_secs(4);
/// The clipboard's part of it at most, so that a save always has some of the time left.
const SESSION_END_CLIPBOARD_WAIT: Duration = Duration::from_secs(2);

/// The session ends (WM_ENDSESSION): waits for the pictures still being saved, at most
/// `limit`. Whether all were.
pub(crate) fn finish_saves_for_session_end(limit: Duration) -> bool {
    let left = SAVES.with(|saves| saves.wait(limit));
    if left > 0 {
        warn!(left, "session end: a picture may not be saved in time");
    }
    left == 0
}

/// Waits for the Open with change under way, at most `limit`. Whether it is done: one cut
/// short is made good at the next start, which applies the saved choice again.
pub(crate) fn finish_open_with(limit: Duration) -> bool {
    let done = OPEN_WITH.with(|work| work.wait(limit)) == 0;
    if !done {
        warn!("Open with: the change is left to the next start");
    }
    done
}

unsafe extern "system" fn core_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Handled by the loop; inside a modal loop the events wait in the channel.
        WM_SNIP_WAKE => LRESULT(0),
        // Only while the Alt+PrtScn toast can show (`App::sync_clipboard_listener`).
        WM_CLIPBOARDUPDATE => {
            post([Event::ClipboardChanged]);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            snip_win::invalidate_monitors_if_changed(msg, wp.0);
            // SAFETY: the default handling with the message's own arguments.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_WTSSESSION_CHANGE | WM_POWERBROADCAST | WM_DISPLAYCHANGE => {
            use windows::Win32::UI::WindowsAndMessaging::{
                PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, WTS_CONSOLE_CONNECT,
                WTS_REMOTE_CONNECT,
            };
            let back = match (msg, wp.0 as u32) {
                (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) => {
                    info!("system resumed from sleep");
                    Some(Event::Back(CloseReason::Suspending))
                }
                (WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT) => {
                    Some(Event::Back(CloseReason::SessionDisconnected))
                }
                _ => None,
            };
            // Often sent rather than posted, so the loop does not see them: the event goes
            // through the channel, whose wake-up message is posted.
            if msg == WM_DISPLAYCHANGE {
                // The capture items and monitor layout cached per monitor may have changed.
                snip_capture::forget_monitors();
                snip_win::invalidate_monitors_cache();
            }
            let display = if msg == WM_POWERBROADCAST && wp.0 == PBT_POWERSETTINGCHANGE as usize {
                snip_win::session_display_state(lp)
            } else {
                None
            };
            // PowerMonitorOn, from GUID_SESSION_DISPLAY_STATUS only.
            let on = (display == Some(1)).then_some(Event::DisplayOn);
            let close = windows_close_reason(msg, wp.0, display).map(Event::CloseOverlay);
            let stop = recording_stop_reason(msg, wp.0, display).map(Event::StopRecording);
            let unlocked = (msg == WM_WTSSESSION_CHANGE && wp.0 == WTS_SESSION_UNLOCK as usize)
                .then_some(Event::Unlocked);
            let locked = matches!(close, Some(Event::CloseOverlay(CloseReason::SessionLocked)));
            if locked || unlocked.is_some() {
                // Ahead of the mailbox, which other work may hold up.
                NOTICE_GATE.with(|cell| {
                    if let Ok(slot) = cell.try_borrow()
                        && let Some(gate) = slot.as_ref()
                    {
                        gate.heard(locked);
                    }
                });
            }
            if close.is_some()
                || stop.is_some()
                || unlocked.is_some()
                || on.is_some()
                || back.is_some()
            {
                post(
                    close
                        .into_iter()
                        .chain(stop)
                        .chain(unlocked)
                        .chain(on)
                        .chain(back),
                );
            }
            // SAFETY: the default handling with the message's own arguments (TRUE for
            // WM_POWERBROADCAST).
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        // Ask about unsaved pictures only after returning FALSE to Windows.
        // The reason goes once all are resolved (`App::serve_editors`).
        WM_QUERYENDSESSION => {
            let unsaved = UNSAVED_EDITORS.get();
            let mut block = END_BLOCK.get();
            let answer = block.query(unsaved, lp.0);
            END_BLOCK.set(block);
            match answer {
                EndAnswer::Allow => {
                    if unsaved > 0 && lp.0 & ENDSESSION_CRITICAL != 0 {
                        warn!(unsaved, "session end: forced, unsaved edits are lost");
                    }
                    LRESULT(1)
                }
                EndAnswer::Block { set_reason } => {
                    if set_reason {
                        // SAFETY: our own top-level window; the string is static.
                        let made =
                            unsafe { ShutdownBlockReasonCreate(hwnd, w!("Unsaved screenshots")) };
                        if let Err(e) = made {
                            warn!("session end: cannot set the block's reason: {e}");
                        }
                    }
                    info!(unsaved, "session end: held back for unsaved screenshots");
                    post([Event::AskUnsaved]);
                    LRESULT(0)
                }
            }
        }
        WM_ENDSESSION => {
            EndBlock::cancel_retry();
            if wp.0 != 0 {
                with_window_watch(Watch::stop);
                let started = Instant::now();
                // The session ends and the process may be ended without notice after this
                // returns: render the clipboard now, without the picture of a capture still
                // being read back (this thread, which would send it, waits for the render).
                drop_due_picture();
                SYSTEM.with(|cell| {
                    if let Ok(slot) = cell.try_borrow()
                        && let Some(system) = slot.as_ref()
                        && let Ok(mut system) = system.try_borrow_mut()
                    {
                        system.exit(Some(SESSION_END_CLIPBOARD_WAIT));
                    }
                });
                flush_settings_for_session_end();
                finish_saves_for_session_end(SESSION_END_LIMIT.saturating_sub(started.elapsed()));
                finish_open_with(SESSION_END_LIMIT.saturating_sub(started.elapsed()));
            }
            LRESULT(0)
        }
        // SAFETY: the default handling with the message's own arguments.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// The bit that marks a pin's "Save as" job on the saving thread: no capture's number
/// has it ([`App::save_pin_to`]).
const PIN_SAVE: u64 = 1 << 63;

/// What a pin's menu or keys ask of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PinAction {
    /// Copy (Ctrl+C).
    Copy,
    /// Save as (Ctrl+S).
    SaveAs,
    Edit,
    /// Zoom 100% (Ctrl+0).
    Zoom100,
    /// Zoom in or out this many steps (Ctrl+plus, Ctrl+minus).
    ZoomBy(i32),
    /// The opacity, in percent (the menu's slider).
    Opacity(u8),
    Close,
    CloseAll,
    /// Open the pin's menu (the menu key).
    Menu,
    /// Let the mouse through the pin (its menu's "Click-through").
    ClickThrough,
    /// Bring back the last pin closed ("Restore closed pin", Ctrl+Shift+T).
    Restore,
    /// Hide every pin (its menu's "Hide all pins").
    HideAll,
}

/// What the pin menu's row `item` does, with the menu's opacity `opacity` then.
fn pin_menu_action(item: TrayItem, opacity: Option<u8>) -> Option<PinAction> {
    Some(match item {
        TrayItem::PinCopy => PinAction::Copy,
        TrayItem::PinSaveAs => PinAction::SaveAs,
        TrayItem::PinEdit => PinAction::Edit,
        TrayItem::PinZoom100 => PinAction::Zoom100,
        TrayItem::PinOpacity => PinAction::Opacity(opacity?),
        TrayItem::PinClose => PinAction::Close,
        TrayItem::PinCloseAll | TrayItem::ClosePins => PinAction::CloseAll,
        TrayItem::PinClickThrough => PinAction::ClickThrough,
        TrayItem::RestorePin => PinAction::Restore,
        TrayItem::PinHideAll | TrayItem::HidePins => PinAction::HideAll,
        _ => return None,
    })
}

/// What key `vk` (with Ctrl, Shift or not) does on a focused pin; Esc and the arrows it
/// handles itself.
fn pin_key(vk: u16, ctrl: bool, shift: bool) -> Option<PinAction> {
    // T: Ctrl+Shift+T brings the last closed pin back, as a browser's closed tab.
    if (vk, ctrl, shift) == (0x54, true, true) {
        return Some(PinAction::Restore);
    }
    Some(match (vk, ctrl) {
        // C, S; 0 and VK_NUMPAD0; VK_OEM_PLUS and VK_ADD; VK_OEM_MINUS and VK_SUBTRACT.
        (0x43, true) => PinAction::Copy,
        (0x53, true) => PinAction::SaveAs,
        (0x30 | 0x60, true) => PinAction::Zoom100,
        (0xBB | 0x6B, true) => PinAction::ZoomBy(1),
        (0xBD | 0x6D, true) => PinAction::ZoomBy(-1),
        // VK_APPS, the menu key.
        (0x5D, _) => PinAction::Menu,
        _ => return None,
    })
}

fn log_rejected_notification(args: &str) {
    if args.is_empty() {
        info!("notification: activated without arguments");
    } else {
        warn!("notification: a click with arguments Facet does not know");
    }
}

#[cfg(test)]
mod tests;
